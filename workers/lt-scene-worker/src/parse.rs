//! A bounded glTF 2.0 subset.
//!
//! JSON is `serde_json`. Binary chunks and granted buffers are copied into
//! owned vectors under the budgets below. The worker never opens a path:
//! callers supply external bytes through the grant callback.

use serde_json::Value;

use crate::math::{self, Mat4};
use lt_format_api::{ExternalBuffer, Limit, ProviderError, SceneBounds, classify_buffer_uri};

/// JSON chunk budget.
pub const MAX_JSON: usize = 1 << 20;
/// Sum of buffer and granted image bytes.
pub const MAX_BUFFERS: usize = 8 << 20;
/// `POSITION` vertices across the meshes that are drawn.
pub const MAX_VERTICES: usize = 65_536;
/// Index scalars.
pub const MAX_INDICES: usize = 196_608;
/// Triangles stored for rasterization.
pub const MAX_TRIANGLES: usize = 65_536;
/// Maximum number of buffer entries in one document.
pub const MAX_BUFFER_COUNT: usize = 32;
/// Meshes in the document.
pub const MAX_MESHES: usize = 32;
/// Images and textures. They are classified and, when external, granted, not sampled.
pub const MAX_TEXTURES: usize = 8;
/// Nodes.
pub const MAX_NODES: usize = 128;
/// GLB or glTF source, JSON plus buffers.
pub const FILE_CAP: usize = MAX_JSON + MAX_BUFFERS;
/// Still-preview edge length.
pub const PREVIEW_EDGE: u32 = 96;

/// `asset.generator` value that aborts the worker process.
pub const FAULT_CRASH: &str = "leafturn-fault-crash";

/// What to do when the document asks the worker to crash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// Return [`ProviderError::Corrupt`]. Unit tests use this.
    Report,
    /// Abort the process. The worker binaries use this.
    Abort,
}

/// One triangle in world space.
#[derive(Clone, Copy, Debug)]
pub struct Triangle {
    /// Positions in glTF metres.
    pub position: [[f32; 3]; 3],
    /// Unit face normal.
    pub normal: [f32; 3],
    /// Linear base colour, 0–255.
    pub color: [u8; 3],
}

/// A scene the rasterizer can draw.
#[derive(Clone, Debug)]
pub struct Scene {
    /// Triangles admitted under the budgets.
    pub triangles: Vec<Triangle>,
    /// Bounds reported to the host.
    pub bounds: SceneBounds,
}

impl Scene {
    /// Centre and radius of the drawn triangles, in glTF metres.
    #[must_use]
    pub fn center_radius(&self) -> ([f32; 3], f32) {
        if self.triangles.is_empty() {
            return ([0.0; 3], 1.0);
        }
        let mut min = [f32::MAX; 3];
        let mut max = [f32::MIN; 3];
        for triangle in &self.triangles {
            for position in triangle.position {
                for axis in 0..3 {
                    min[axis] = min[axis].min(position[axis]);
                    max[axis] = max[axis].max(position[axis]);
                }
            }
        }
        let center = [
            (min[0] + max[0]) * 0.5,
            (min[1] + max[1]) * 0.5,
            (min[2] + max[2]) * 0.5,
        ];
        let extent = math::sub(max, min);
        let radius = (0.5 * math::length(extent)).max(1.0e-3);
        (center, radius)
    }
}

fn corrupt(message: impl Into<String>) -> ProviderError {
    ProviderError::Corrupt(message.into())
}

/// Parses a GLB or a glTF JSON document.
///
/// `grant` is called with a normalised relative URI. It must not open a path
/// itself; the host already decided which names are readable.
///
/// # Errors
///
/// Typed parse failures. [`Fault::Abort`] does not return for the crash generator.
pub fn parse(
    bytes: &[u8],
    mut grant: impl FnMut(&str) -> Result<Vec<u8>, ProviderError>,
    fault: Fault,
) -> Result<Scene, ProviderError> {
    if bytes.len() > FILE_CAP {
        return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
    }
    let (json, bin) = if bytes.starts_with(b"glTF") {
        split_glb(bytes)?
    } else {
        if bytes.len() > MAX_JSON {
            return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
        }
        let text = std::str::from_utf8(bytes).map_err(|_| corrupt("glTF JSON is not UTF-8"))?;
        (text.to_owned(), None)
    };
    let root: Value = serde_json::from_str(&json).map_err(|_| corrupt("glTF JSON is malformed"))?;
    let generator = root
        .pointer("/asset/generator")
        .and_then(Value::as_str)
        .unwrap_or("");
    if generator == FAULT_CRASH {
        match fault {
            Fault::Abort => std::process::abort(),
            Fault::Report => return Err(corrupt(FAULT_CRASH)),
        }
    }
    let version = root
        .pointer("/asset/version")
        .and_then(Value::as_str)
        .ok_or_else(|| corrupt("asset.version is missing"))?;
    if !version.starts_with("2.") && version != "2" {
        return Err(corrupt("only glTF 2.0 is supported"));
    }
    if root
        .get("extensionsRequired")
        .and_then(Value::as_array)
        .is_some_and(|required| !required.is_empty())
    {
        return Err(corrupt("extensionsRequired is not supported"));
    }
    let mut used = 0_usize;
    let buffers = load_buffers(&root, bin, &mut grant, &mut used)?;
    load_images(&root, &mut grant, &mut used)?;
    build_scene(&root, &buffers)
}

fn split_glb(bytes: &[u8]) -> Result<(String, Option<Vec<u8>>), ProviderError> {
    if bytes.len() < 12 {
        return Err(ProviderError::Truncated);
    }
    let version = u32::from_le_bytes(bytes[4..8].try_into().expect("four bytes"));
    let length = usize::try_from(u32::from_le_bytes(
        bytes[8..12].try_into().expect("four bytes"),
    ))
    .map_err(|_| corrupt("GLB length"))?;
    if version != 2 {
        return Err(corrupt("GLB version is not 2"));
    }
    if length != bytes.len() {
        return Err(ProviderError::Truncated);
    }
    let mut offset = 12;
    let mut json = None;
    let mut bin = None;
    let mut first = true;
    while offset < bytes.len() {
        if bytes.len() - offset < 8 {
            return Err(ProviderError::Truncated);
        }
        let chunk_len = usize::try_from(u32::from_le_bytes(
            bytes[offset..offset + 4].try_into().expect("four bytes"),
        ))
        .map_err(|_| corrupt("GLB chunk length"))?;
        let chunk_type = u32::from_le_bytes(
            bytes[offset + 4..offset + 8]
                .try_into()
                .expect("four bytes"),
        );
        let start = offset + 8;
        let end = start
            .checked_add(chunk_len)
            .filter(|end| *end <= bytes.len())
            .ok_or(ProviderError::Truncated)?;
        let data = &bytes[start..end];
        match chunk_type {
            0x4E4F_534A => {
                if !first {
                    return Err(corrupt("JSON chunk is not first"));
                }
                if json.is_some() {
                    return Err(corrupt("GLB has two JSON chunks"));
                }
                if data.len() > MAX_JSON {
                    return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
                }
                let text =
                    std::str::from_utf8(data).map_err(|_| corrupt("GLB JSON is not UTF-8"))?;
                json = Some(text.trim_end_matches([' ', '\0']).to_owned());
            }
            0x004E_4942 => {
                if bin.is_some() {
                    return Err(corrupt("GLB has two BIN chunks"));
                }
                if data.len() > MAX_BUFFERS {
                    return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
                }
                bin = Some(data.to_vec());
            }
            _ => return Err(corrupt("unknown GLB chunk")),
        }
        first = false;
        offset = end;
    }
    Ok((json.ok_or_else(|| corrupt("GLB has no JSON chunk"))?, bin))
}

fn load_buffers(
    root: &Value,
    bin: Option<Vec<u8>>,
    grant: &mut impl FnMut(&str) -> Result<Vec<u8>, ProviderError>,
    used: &mut usize,
) -> Result<Vec<Vec<u8>>, ProviderError> {
    let Some(list) = root.get("buffers").and_then(Value::as_array) else {
        return Err(corrupt("buffers are missing"));
    };
    if list.is_empty() {
        return Err(corrupt("buffers are missing"));
    }
    if list.len() > MAX_BUFFER_COUNT {
        return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
    }
    let mut buffers = Vec::with_capacity(list.len());
    for (index, buffer) in list.iter().enumerate() {
        let byte_length = required_usize(buffer, "byteLength")?;
        admit(used, byte_length)?;
        let bytes = match buffer.get("uri") {
            None => {
                if index != 0 {
                    return Err(corrupt("only the first buffer may omit its URI"));
                }
                take_prefix(
                    bin.as_deref()
                        .ok_or_else(|| corrupt("GLB has no BIN chunk"))?,
                    byte_length,
                )?
            }
            Some(Value::String(uri)) => match classify_buffer_uri(uri)? {
                ExternalBuffer::Inline(data) => take_prefix(&data, byte_length)?,
                ExternalBuffer::Relative(name) => {
                    let data = grant(&name)?;
                    admit(used, data.len().saturating_sub(byte_length))?;
                    take_prefix(&data, byte_length)?
                }
            },
            Some(_) => return Err(corrupt("buffer URI is not a string")),
        };
        buffers.push(bytes);
    }
    Ok(buffers)
}

fn load_images(
    root: &Value,
    grant: &mut impl FnMut(&str) -> Result<Vec<u8>, ProviderError>,
    used: &mut usize,
) -> Result<(), ProviderError> {
    for key in ["images", "textures"] {
        if root
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|items| items.len() > MAX_TEXTURES)
        {
            return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
        }
    }
    let Some(images) = root.get("images").and_then(Value::as_array) else {
        return Ok(());
    };
    for image in images {
        let uri = match image.get("uri") {
            None => continue,
            Some(Value::String(uri)) => uri,
            Some(_) => return Err(corrupt("image URI is not a string")),
        };
        match classify_buffer_uri(uri)? {
            ExternalBuffer::Inline(data) => admit(used, data.len())?,
            ExternalBuffer::Relative(name) => {
                let data = grant(&name)?;
                admit(used, data.len())?;
            }
        }
    }
    Ok(())
}

fn admit(used: &mut usize, extra: usize) -> Result<(), ProviderError> {
    let next = used.saturating_add(extra);
    if extra > MAX_BUFFERS || next > MAX_BUFFERS {
        return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
    }
    *used = next;
    Ok(())
}

fn take_prefix(bytes: &[u8], length: usize) -> Result<Vec<u8>, ProviderError> {
    if bytes.len() < length {
        return Err(ProviderError::Truncated);
    }
    Ok(bytes[..length].to_vec())
}

struct Node {
    local: Mat4,
    mesh: Option<usize>,
    children: Vec<usize>,
}

fn build_scene(root: &Value, buffers: &[Vec<u8>]) -> Result<Scene, ProviderError> {
    let views = root.get("bufferViews").and_then(Value::as_array);
    let accessors = root
        .get("accessors")
        .and_then(Value::as_array)
        .ok_or_else(|| corrupt("accessors are missing"))?;
    let materials = root.get("materials").and_then(Value::as_array);
    let mesh_values = root
        .get("meshes")
        .and_then(Value::as_array)
        .ok_or_else(|| corrupt("meshes are missing"))?;
    if mesh_values.len() > MAX_MESHES {
        return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
    }
    let nodes = load_nodes(root)?;
    if nodes.len() > MAX_NODES {
        return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
    }
    reject_cycles(&nodes)?;
    let mut triangles = Vec::new();
    let mut vertices = 0_usize;
    let mut indices_used = 0_usize;
    let roots = scene_roots(root, nodes.len())?;
    if roots.is_empty() && nodes.is_empty() {
        for mesh in 0..mesh_values.len() {
            emit_mesh(
                mesh,
                &math::identity(),
                mesh_values,
                materials,
                accessors,
                views,
                buffers,
                &mut triangles,
                &mut vertices,
                &mut indices_used,
            )?;
        }
    } else {
        for root_index in roots {
            emit_node(
                root_index,
                &math::identity(),
                &nodes,
                mesh_values,
                materials,
                accessors,
                views,
                buffers,
                &mut triangles,
                &mut vertices,
                &mut indices_used,
            )?;
        }
    }
    if triangles.is_empty() {
        return Err(corrupt("scene has no triangles"));
    }
    let bounds = bounds_of(
        &triangles,
        u32::try_from(nodes.len()).unwrap_or(u32::MAX),
        mesh_values.len(),
    )?;
    Ok(Scene { triangles, bounds })
}

fn bounds_of(
    triangles: &[Triangle],
    nodes: u32,
    meshes: usize,
) -> Result<SceneBounds, ProviderError> {
    let mut min = [f32::MAX; 3];
    let mut max = [f32::MIN; 3];
    for triangle in triangles {
        for position in triangle.position {
            for axis in 0..3 {
                min[axis] = min[axis].min(position[axis]);
                max[axis] = max[axis].max(position[axis]);
            }
        }
    }
    let mm = |metres: f32| -> Result<i32, ProviderError> {
        if !metres.is_finite() {
            return Err(corrupt("non-finite position"));
        }
        let scaled = f64::from(metres) * 1000.0;
        if !(-2.0e9..2.0e9).contains(&scaled) {
            return Err(corrupt("bounds overflow"));
        }
        #[allow(clippy::cast_possible_truncation)]
        Ok(scaled.round() as i32)
    };
    Ok(SceneBounds {
        min_x: mm(min[0])?,
        min_y: mm(min[1])?,
        min_z: mm(min[2])?,
        max_x: mm(max[0])?,
        max_y: mm(max[1])?,
        max_z: mm(max[2])?,
        triangles: u32::try_from(triangles.len()).unwrap_or(u32::MAX),
        nodes,
        meshes: u32::try_from(meshes).unwrap_or(u32::MAX),
    })
}

fn load_nodes(root: &Value) -> Result<Vec<Node>, ProviderError> {
    let Some(list) = root.get("nodes").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    if list.len() > MAX_NODES {
        return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
    }
    list.iter().map(one_node).collect()
}

fn one_node(value: &Value) -> Result<Node, ProviderError> {
    if value.get("matrix").is_some()
        && (value.get("translation").is_some()
            || value.get("rotation").is_some()
            || value.get("scale").is_some())
    {
        return Err(corrupt("a node mixes matrix and TRS"));
    }
    let local = if let Some(matrix) = value.get("matrix") {
        Mat4(f32_array::<16>(matrix, 16)?)
    } else {
        let translation = optional_vec3(value, "translation")?.unwrap_or([0.0; 3]);
        let scale = optional_vec3(value, "scale")?.unwrap_or([1.0; 3]);
        let rotation = match optional_floats(value, "rotation", 4)? {
            Some(values) => [values[0], values[1], values[2], values[3]],
            None => [0.0, 0.0, 0.0, 1.0],
        };
        trs(translation, rotation, scale)
    };
    if local
        .0
        .iter()
        .any(|value| !value.is_finite() || value.abs() > 1.0e6)
    {
        return Err(corrupt("non-finite or unbounded node transform"));
    }
    let mesh = value.get("mesh").map(array_index).transpose()?;
    let children = value
        .get("children")
        .and_then(Value::as_array)
        .map(|children| children.iter().map(array_index).collect())
        .transpose()?
        .unwrap_or_default();
    Ok(Node {
        local,
        mesh,
        children,
    })
}

fn trs(translation: [f32; 3], rotation: [f32; 4], scale: [f32; 3]) -> Mat4 {
    let (x, y, z, w) = (rotation[0], rotation[1], rotation[2], rotation[3]);
    let (xx, yy, zz) = (x * x, y * y, z * z);
    let (xy, xz, yz) = (x * y, x * z, y * z);
    let (wx, wy, wz) = (w * x, w * y, w * z);
    let mut matrix = Mat4([
        1.0 - 2.0 * (yy + zz),
        2.0 * (xy + wz),
        2.0 * (xz - wy),
        0.0,
        2.0 * (xy - wz),
        1.0 - 2.0 * (xx + zz),
        2.0 * (yz + wx),
        0.0,
        2.0 * (xz + wy),
        2.0 * (yz - wx),
        1.0 - 2.0 * (xx + yy),
        0.0,
        translation[0],
        translation[1],
        translation[2],
        1.0,
    ]);
    for row in 0..3 {
        matrix.0[row] *= scale[0];
        matrix.0[4 + row] *= scale[1];
        matrix.0[8 + row] *= scale[2];
    }
    matrix
}

fn reject_cycles(nodes: &[Node]) -> Result<(), ProviderError> {
    let mut has_parent = vec![false; nodes.len()];
    for node in nodes {
        for &child in &node.children {
            if child >= nodes.len() {
                return Err(corrupt("node child is out of range"));
            }
            if has_parent[child] {
                return Err(corrupt("node has multiple parents"));
            }
            has_parent[child] = true;
        }
    }
    let mut color = vec![0_u8; nodes.len()];
    for index in 0..nodes.len() {
        visit(index, nodes, &mut color)?;
    }
    Ok(())
}

fn visit(index: usize, nodes: &[Node], color: &mut [u8]) -> Result<(), ProviderError> {
    if color[index] == 1 {
        return Err(corrupt("cyclic node graph"));
    }
    if color[index] == 2 {
        return Ok(());
    }
    color[index] = 1;
    for &child in &nodes[index].children {
        visit(child, nodes, color)?;
    }
    color[index] = 2;
    Ok(())
}

fn scene_roots(root: &Value, node_count: usize) -> Result<Vec<usize>, ProviderError> {
    let Some(scenes) = root.get("scenes").and_then(Value::as_array) else {
        return Ok(if node_count == 0 {
            Vec::new()
        } else {
            (0..node_count).collect()
        });
    };
    let index = root.get("scene").map(array_index).transpose()?.unwrap_or(0);
    let scene = scenes
        .get(index)
        .ok_or_else(|| corrupt("scene index is out of range"))?;
    let roots = scene
        .get("nodes")
        .and_then(Value::as_array)
        .map(|nodes| nodes.iter().map(array_index).collect::<Result<Vec<_>, _>>())
        .transpose()?
        .unwrap_or_default();
    let mut seen = vec![false; node_count];
    for &root_index in &roots {
        if root_index >= node_count {
            return Err(corrupt("node index is out of range"));
        }
        if seen[root_index] {
            return Err(corrupt("duplicate scene root node"));
        }
        seen[root_index] = true;
    }
    Ok(roots)
}

#[allow(clippy::too_many_arguments)]
fn emit_node(
    index: usize,
    parent: &Mat4,
    nodes: &[Node],
    meshes: &[Value],
    materials: Option<&Vec<Value>>,
    accessors: &[Value],
    views: Option<&Vec<Value>>,
    buffers: &[Vec<u8>],
    triangles: &mut Vec<Triangle>,
    vertices: &mut usize,
    indices_used: &mut usize,
) -> Result<(), ProviderError> {
    if index >= nodes.len() {
        return Err(corrupt("node index is out of range"));
    }
    let world = math::mul(parent, &nodes[index].local);
    if let Some(mesh) = nodes[index].mesh {
        emit_mesh(
            mesh,
            &world,
            meshes,
            materials,
            accessors,
            views,
            buffers,
            triangles,
            vertices,
            indices_used,
        )?;
    }
    for &child in &nodes[index].children {
        emit_node(
            child,
            &world,
            nodes,
            meshes,
            materials,
            accessors,
            views,
            buffers,
            triangles,
            vertices,
            indices_used,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_mesh(
    index: usize,
    world: &Mat4,
    meshes: &[Value],
    materials: Option<&Vec<Value>>,
    accessors: &[Value],
    views: Option<&Vec<Value>>,
    buffers: &[Vec<u8>],
    triangles: &mut Vec<Triangle>,
    vertices: &mut usize,
    indices_used: &mut usize,
) -> Result<(), ProviderError> {
    let mesh = meshes
        .get(index)
        .ok_or_else(|| corrupt("mesh index is out of range"))?;
    let primitives = mesh
        .get("primitives")
        .and_then(Value::as_array)
        .ok_or_else(|| corrupt("mesh has no primitives"))?;
    for primitive in primitives {
        emit_primitive(
            primitive,
            world,
            materials,
            accessors,
            views,
            buffers,
            triangles,
            vertices,
            indices_used,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_primitive(
    primitive: &Value,
    world: &Mat4,
    materials: Option<&Vec<Value>>,
    accessors: &[Value],
    views: Option<&Vec<Value>>,
    buffers: &[Vec<u8>],
    triangles: &mut Vec<Triangle>,
    vertices: &mut usize,
    indices_used: &mut usize,
) -> Result<(), ProviderError> {
    if primitive
        .get("mode")
        .and_then(Value::as_u64)
        .is_some_and(|mode| mode != 4)
    {
        return Err(corrupt("only TRIANGLES primitives are supported"));
    }
    let attributes = primitive
        .get("attributes")
        .ok_or_else(|| corrupt("primitive has no attributes"))?;
    let position_index = attributes
        .get("POSITION")
        .map(array_index)
        .transpose()?
        .ok_or_else(|| corrupt("POSITION is missing"))?;
    let positions = read_vec3(accessors, views, buffers, position_index)?;
    if positions.len() > MAX_VERTICES || vertices.saturating_add(positions.len()) > MAX_VERTICES {
        return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
    }
    *vertices += positions.len();
    let colors = attributes
        .get("COLOR_0")
        .map(array_index)
        .transpose()?
        .map(|index| read_color(accessors, views, buffers, index, positions.len()))
        .transpose()?;
    let material = primitive
        .get("material")
        .map(array_index)
        .transpose()?
        .map(|index| material_color(materials, index))
        .transpose()?
        .unwrap_or([255, 255, 255]);
    let indices = primitive
        .get("indices")
        .map(array_index)
        .transpose()?
        .map(|index| read_indices(accessors, views, buffers, index, positions.len()))
        .transpose()?;
    let color_of = |index: usize| -> [u8; 3] {
        match &colors {
            Some(colors) => mul_color(colors[index], material),
            None => material,
        }
    };
    let corners: Vec<([f32; 3], [u8; 3])> = if let Some(indices) = indices {
        if indices.len() > MAX_INDICES || indices_used.saturating_add(indices.len()) > MAX_INDICES {
            return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
        }
        *indices_used += indices.len();
        indices
            .into_iter()
            .map(|index| (positions[index], color_of(index)))
            .collect()
    } else {
        if !positions.len().is_multiple_of(3) {
            return Err(corrupt("POSITION count is not a multiple of 3"));
        }
        positions
            .into_iter()
            .enumerate()
            .map(|(index, position)| (position, color_of(index)))
            .collect()
    };
    if !corners.len().is_multiple_of(3) {
        return Err(corrupt("index count is not a multiple of 3"));
    }
    for corner in corners.as_chunks::<3>().0 {
        if triangles.len() >= MAX_TRIANGLES {
            return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
        }
        let position = [
            point(world, corner[0].0)?,
            point(world, corner[1].0)?,
            point(world, corner[2].0)?,
        ];
        let Some(normal) = face_normal(position) else {
            continue;
        };
        triangles.push(Triangle {
            position,
            normal,
            color: corner[0].1,
        });
    }
    Ok(())
}

fn point(world: &Mat4, position: [f32; 3]) -> Result<[f32; 3], ProviderError> {
    let transformed = math::transform_point(world, position);
    if transformed[3].abs() < 1.0e-8 {
        return Err(corrupt("transform collapsed a vertex"));
    }
    let scale = 1.0 / transformed[3];
    let point = [
        transformed[0] * scale,
        transformed[1] * scale,
        transformed[2] * scale,
    ];
    if point
        .iter()
        .any(|value| !value.is_finite() || value.abs() > 1.0e6)
    {
        return Err(corrupt("non-finite or unbounded vertex"));
    }
    Ok(point)
}

fn face_normal(position: [[f32; 3]; 3]) -> Option<[f32; 3]> {
    let normal = math::cross(
        math::sub(position[1], position[0]),
        math::sub(position[2], position[0]),
    );
    let len = math::length(normal);
    if len < 1.0e-8 {
        None
    } else {
        Some(math::scale(normal, 1.0 / len))
    }
}

fn mul_color(vertex: [u8; 3], material: [u8; 3]) -> [u8; 3] {
    let channel = |left: u8, right: u8| -> u8 {
        let mixed = u16::from(left) * u16::from(right) / 255;
        u8::try_from(mixed).unwrap_or(255)
    };
    [
        channel(vertex[0], material[0]),
        channel(vertex[1], material[1]),
        channel(vertex[2], material[2]),
    ]
}

fn material_color(materials: Option<&Vec<Value>>, index: usize) -> Result<[u8; 3], ProviderError> {
    let material = materials
        .and_then(|materials| materials.get(index))
        .ok_or_else(|| corrupt("material index is out of range"))?;
    let factor = material
        .pointer("/pbrMetallicRoughness/baseColorFactor")
        .map(|value| f32_array::<4>(value, 4))
        .transpose()?
        .unwrap_or([1.0, 1.0, 1.0, 1.0]);
    Ok([
        byte_unit(factor[0])?,
        byte_unit(factor[1])?,
        byte_unit(factor[2])?,
    ])
}

fn byte_unit(value: f32) -> Result<u8, ProviderError> {
    if !value.is_finite() {
        return Err(corrupt("non-finite colour"));
    }
    let scaled = (value.clamp(0.0, 1.0) * 255.0).round();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(scaled as u8)
}

fn read_vec3(
    accessors: &[Value],
    views: Option<&Vec<Value>>,
    buffers: &[Vec<u8>],
    index: usize,
) -> Result<Vec<[f32; 3]>, ProviderError> {
    let (bytes, count, stride) = accessor_bytes(accessors, views, buffers, index, 5126, 12)?;
    if accessors
        .get(index)
        .and_then(|accessor| accessor.get("type"))
        .and_then(Value::as_str)
        != Some("VEC3")
    {
        return Err(corrupt("POSITION is not VEC3"));
    }
    if count > MAX_VERTICES {
        return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
    }
    let mut out = Vec::with_capacity(count);
    for vertex in 0..count {
        let start = vertex * stride;
        out.push([
            read_f32(&bytes[start..])?,
            read_f32(&bytes[start + 4..])?,
            read_f32(&bytes[start + 8..])?,
        ]);
    }
    Ok(out)
}

fn read_color(
    accessors: &[Value],
    views: Option<&Vec<Value>>,
    buffers: &[Vec<u8>],
    index: usize,
    vertices: usize,
) -> Result<Vec<[u8; 3]>, ProviderError> {
    let kind = accessors
        .get(index)
        .and_then(|accessor| accessor.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let components = match kind {
        "VEC3" => 3,
        "VEC4" => 4,
        _ => return Err(corrupt("COLOR_0 is not a float vector")),
    };
    let (bytes, count, stride) =
        accessor_bytes(accessors, views, buffers, index, 5126, components * 4)?;
    if count != vertices {
        return Err(corrupt("COLOR_0 count does not match POSITION"));
    }
    let mut out = Vec::with_capacity(count);
    for vertex in 0..count {
        let start = vertex * stride;
        out.push([
            byte_unit(read_f32(&bytes[start..])?)?,
            byte_unit(read_f32(&bytes[start + 4..])?)?,
            byte_unit(read_f32(&bytes[start + 8..])?)?,
        ]);
    }
    Ok(out)
}

fn read_indices(
    accessors: &[Value],
    views: Option<&Vec<Value>>,
    buffers: &[Vec<u8>],
    index: usize,
    vertices: usize,
) -> Result<Vec<usize>, ProviderError> {
    let accessor = accessors
        .get(index)
        .ok_or_else(|| corrupt("accessor is out of range"))?;
    if accessor.get("type").and_then(Value::as_str) != Some("SCALAR") {
        return Err(corrupt("indices are not SCALAR"));
    }
    let component = accessor
        .get("componentType")
        .and_then(Value::as_u64)
        .ok_or_else(|| corrupt("componentType is missing"))?;
    let width = match component {
        5121 => 1,
        5123 => 2,
        5125 => 4,
        _ => return Err(corrupt("unsupported index component type")),
    };
    let (bytes, count, stride) =
        accessor_bytes(accessors, views, buffers, index, component, width)?;
    if count > MAX_INDICES {
        return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
    }
    let mut out = Vec::with_capacity(count);
    for item in 0..count {
        let start = item * stride;
        let value = match width {
            1 => usize::from(bytes[start]),
            2 => usize::from(u16::from_le_bytes(
                bytes[start..start + 2].try_into().expect("two bytes"),
            )),
            _ => usize::try_from(u32::from_le_bytes(
                bytes[start..start + 4].try_into().expect("four bytes"),
            ))
            .map_err(|_| corrupt("index does not fit"))?,
        };
        if value >= vertices {
            return Err(corrupt("index is out of range"));
        }
        out.push(value);
    }
    Ok(out)
}

fn accessor_bytes<'a>(
    accessors: &'a [Value],
    views: Option<&'a Vec<Value>>,
    buffers: &'a [Vec<u8>],
    index: usize,
    component: u64,
    tight: usize,
) -> Result<(&'a [u8], usize, usize), ProviderError> {
    let accessor = accessors
        .get(index)
        .ok_or_else(|| corrupt("accessor is out of range"))?;
    if accessor.get("sparse").is_some() {
        return Err(corrupt("sparse accessors are not supported"));
    }
    if accessor.get("componentType").and_then(Value::as_u64) != Some(component) {
        return Err(corrupt("unsupported component type"));
    }
    let count = array_index(
        accessor
            .get("count")
            .ok_or_else(|| corrupt("count is missing"))?,
    )?;
    let view_index = accessor
        .get("bufferView")
        .map(array_index)
        .transpose()?
        .ok_or_else(|| corrupt("bufferView is missing"))?;
    let view = views
        .and_then(|views| views.get(view_index))
        .ok_or_else(|| corrupt("bufferView is out of range"))?;
    let buffer_index = array_index(
        view.get("buffer")
            .ok_or_else(|| corrupt("buffer is missing"))?,
    )?;
    let buffer = buffers
        .get(buffer_index)
        .ok_or_else(|| corrupt("buffer is out of range"))?;
    let view_offset = optional_usize(view, "byteOffset")?.unwrap_or(0);
    let view_length = required_usize(view, "byteLength")?;
    let accessor_offset = optional_usize(accessor, "byteOffset")?.unwrap_or(0);
    let stride = optional_usize(view, "byteStride")?.unwrap_or(tight);
    if stride < tight {
        return Err(corrupt("byteStride is shorter than the element"));
    }
    let start = view_offset
        .checked_add(accessor_offset)
        .ok_or_else(|| corrupt("accessor offset overflow"))?;
    let needed = stride
        .checked_mul(count.saturating_sub(1))
        .and_then(|tail| tail.checked_add(tight))
        .ok_or_else(|| corrupt("accessor range overflow"))?;
    let end = start
        .checked_add(needed)
        .filter(|end| *end <= view_offset.saturating_add(view_length) && *end <= buffer.len())
        .ok_or(ProviderError::Truncated)?;
    if count == 0 {
        return Ok((&[], 0, stride));
    }
    Ok((&buffer[start..end], count, stride))
}

fn read_f32(bytes: &[u8]) -> Result<f32, ProviderError> {
    let raw: [u8; 4] = bytes
        .get(..4)
        .ok_or(ProviderError::Truncated)?
        .try_into()
        .expect("four bytes");
    let value = f32::from_le_bytes(raw);
    if !value.is_finite() {
        return Err(corrupt("non-finite vertex"));
    }
    if value.abs() > 1.0e6 {
        return Err(corrupt("unbounded vertex"));
    }
    Ok(value)
}

fn required_usize(value: &Value, key: &str) -> Result<usize, ProviderError> {
    array_index(
        value
            .get(key)
            .ok_or_else(|| corrupt(format!("{key} is missing")))?,
    )
}

fn optional_usize(value: &Value, key: &str) -> Result<Option<usize>, ProviderError> {
    value.get(key).map(array_index).transpose()
}

fn array_index(value: &Value) -> Result<usize, ProviderError> {
    let number = value.as_u64().ok_or_else(|| corrupt("expected an index"))?;
    usize::try_from(number).map_err(|_| corrupt("index does not fit"))
}

fn f32_array<const N: usize>(value: &Value, len: usize) -> Result<[f32; N], ProviderError> {
    let array = value
        .as_array()
        .ok_or_else(|| corrupt("expected an array"))?;
    if array.len() != len || len != N {
        return Err(corrupt("unexpected array length"));
    }
    let mut out = [0.0; N];
    for (slot, item) in out.iter_mut().zip(array) {
        let number = item.as_f64().ok_or_else(|| corrupt("expected a number"))?;
        if !number.is_finite() || number.abs() > 1.0e6 {
            return Err(corrupt("non-finite or unbounded number"));
        }
        #[allow(clippy::cast_possible_truncation)]
        {
            *slot = number as f32;
        }
    }
    Ok(out)
}

fn optional_vec3(value: &Value, key: &str) -> Result<Option<[f32; 3]>, ProviderError> {
    optional_floats(value, key, 3)?
        .map(|values| Ok([values[0], values[1], values[2]]))
        .transpose()
}

fn optional_floats(
    value: &Value,
    key: &str,
    len: usize,
) -> Result<Option<Vec<f32>>, ProviderError> {
    let Some(item) = value.get(key) else {
        return Ok(None);
    };
    let array = item
        .as_array()
        .ok_or_else(|| corrupt("expected an array"))?;
    if array.len() != len {
        return Err(corrupt("unexpected array length"));
    }
    array
        .iter()
        .map(|item| {
            let number = item.as_f64().ok_or_else(|| corrupt("expected a number"))?;
            if !number.is_finite() || number.abs() > 1.0e6 {
                return Err(corrupt("non-finite or unbounded number"));
            }
            #[allow(clippy::cast_possible_truncation)]
            Ok(number as f32)
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::fixture::glb;

    fn deny(_: &str) -> Result<Vec<u8>, ProviderError> {
        Err(ProviderError::Corrupt("ungranted".into()))
    }

    fn tri_positions() -> Vec<u8> {
        let mut out = Vec::new();
        for p in [[0.0_f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            out.extend(p.into_iter().flat_map(f32::to_le_bytes));
        }
        out
    }

    #[test]
    fn glb_chunk_errors_and_size_caps_are_rejected() {
        // Non-UTF8 glTF JSON.
        assert!(matches!(
            parse(&[0xff, 0xfe], deny, Fault::Report),
            Err(ProviderError::Corrupt(_))
        ));
        // Over MAX_JSON plain glTF.
        let huge_gltf = vec![b' '; MAX_JSON + 1];
        assert_eq!(
            parse(&huge_gltf, deny, Fault::Report).unwrap_err(),
            ProviderError::LimitExceeded(Limit::ReadBytes)
        );
        // GLB with BIN chunk before JSON chunk.
        let mut bad_order = Vec::new();
        bad_order.extend(b"glTF");
        bad_order.extend(2_u32.to_le_bytes());
        bad_order.extend(24_u32.to_le_bytes());
        bad_order.extend(4_u32.to_le_bytes());
        bad_order.extend(0x004E_4942_u32.to_le_bytes());
        bad_order.extend([0_u8; 4]);
        assert!(parse(&bad_order, deny, Fault::Report).is_err());

        // GLB with unknown chunk type.
        let mut unknown = Vec::new();
        let json_bytes = br#"{"asset":{"version":"2.0"}} "#;
        let total = 12 + 8 + json_bytes.len() + 8 + 4;
        unknown.extend(b"glTF");
        unknown.extend(2_u32.to_le_bytes());
        unknown.extend(u32::try_from(total).unwrap().to_le_bytes());
        unknown.extend(u32::try_from(json_bytes.len()).unwrap().to_le_bytes());
        unknown.extend(0x4E4F_534A_u32.to_le_bytes());
        unknown.extend(json_bytes);
        unknown.extend(4_u32.to_le_bytes());
        unknown.extend(0xDEAD_BEEF_u32.to_le_bytes());
        unknown.extend([0_u8; 4]);
        assert!(parse(&unknown, deny, Fault::Report).is_err());

        // Duplicate BIN chunks.
        let mut dup_bin = Vec::new();
        let total = 12 + 8 + json_bytes.len() + 2 * (8 + 4);
        dup_bin.extend(b"glTF");
        dup_bin.extend(2_u32.to_le_bytes());
        dup_bin.extend(u32::try_from(total).unwrap().to_le_bytes());
        dup_bin.extend(u32::try_from(json_bytes.len()).unwrap().to_le_bytes());
        dup_bin.extend(0x4E4F_534A_u32.to_le_bytes());
        dup_bin.extend(json_bytes);
        for _ in 0..2 {
            dup_bin.extend(4_u32.to_le_bytes());
            dup_bin.extend(0x004E_4942_u32.to_le_bytes());
            dup_bin.extend([0_u8; 4]);
        }
        assert!(parse(&dup_bin, deny, Fault::Report).is_err());
    }

    #[test]
    fn u8_u32_indices_vec4_colors_inline_images_and_nodeless_scenes_parse() {
        let mut bin = tri_positions();
        // VEC4 COLOR_0 (3 vertices * 16 bytes = 48 bytes)
        for _ in 0..3 {
            for c in [0.5_f32, 0.25, 0.75, 1.0] {
                bin.extend(c.to_le_bytes());
            }
        }
        let u8_idx_off = bin.len();
        bin.extend([0_u8, 1, 2, 0]);
        let u32_idx_off = bin.len();
        for idx in [0_u32, 1, 2] {
            bin.extend(idx.to_le_bytes());
        }

        // u8 indices + VEC4 colors + no nodes/scenes + inline data: image URI.
        let doc = json!({
            "asset": {"version": "2.0"},
            "images": [{"uri": "data:image/png;base64,AQID"}],
            "materials": [{"pbrMetallicRoughness": {"baseColorFactor": [1.0, 1.0, 1.0, 1.0]}}],
            "meshes": [{"primitives": [{
                "attributes": {"POSITION": 0, "COLOR_0": 1},
                "indices": 2,
                "material": 0
            }]}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"},
                {"bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC4"},
                {"bufferView": 2, "componentType": 5121, "count": 3, "type": "SCALAR"}
            ],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": 36, "byteStride": 12},
                {"buffer": 0, "byteOffset": 36, "byteLength": 48},
                {"buffer": 0, "byteOffset": u8_idx_off, "byteLength": 3}
            ],
            "buffers": [{"byteLength": bin.len()}]
        });
        let scene = parse(&glb(&doc.to_string(), &bin), deny, Fault::Report).unwrap();
        assert_eq!(scene.triangles.len(), 1);
        assert_eq!(scene.bounds.nodes, 0);

        // u32 indices also parse cleanly.
        let mut doc32 = doc;
        doc32["accessors"][2] =
            json!({"bufferView": 2, "componentType": 5125, "count": 3, "type": "SCALAR"});
        doc32["bufferViews"][2] = json!({"buffer": 0, "byteOffset": u32_idx_off, "byteLength": 12});
        let scene32 = parse(&glb(&doc32.to_string(), &bin), deny, Fault::Report).unwrap();
        assert_eq!(scene32.triangles.len(), 1);

        // Bad byteStride (< tight), out-of-range index, duplicate scene root, non-string image URI.
        let mut bad_stride = doc32.clone();
        bad_stride["bufferViews"][0]["byteStride"] = json!(8);
        assert!(parse(&glb(&bad_stride.to_string(), &bin), deny, Fault::Report).is_err());

        let mut dup_root = doc32.clone();
        dup_root["nodes"] = json!([{"mesh": 0}]);
        dup_root["scenes"] = json!([{"nodes": [0, 0]}]);
        assert!(parse(&glb(&dup_root.to_string(), &bin), deny, Fault::Report).is_err());

        let mut bad_img = doc32;
        bad_img["images"] = json!([{"uri": 123}]);
        assert!(parse(&glb(&bad_img.to_string(), &bin), deny, Fault::Report).is_err());
    }

    #[test]
    fn empty_scene_center_radius_returns_unit_sphere() {
        let empty = Scene {
            triangles: Vec::new(),
            bounds: SceneBounds::default(),
        };
        assert_eq!(empty.center_radius(), ([0.0; 3], 1.0));
    }
}
