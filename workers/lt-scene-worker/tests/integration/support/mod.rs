#![allow(dead_code)]

//! Programmatic glTF fixtures. Tests build these in memory; nothing is read
//! from the repository.

use serde_json::{Value, json};

/// Packs a glTF JSON document and an optional BIN chunk into a GLB.
#[must_use]
pub fn glb(json: &str, bin: &[u8]) -> Vec<u8> {
    let json = json.as_bytes();
    let json_pad = (4 - json.len() % 4) % 4;
    let bin_pad = (4 - bin.len() % 4) % 4;
    let json_len = json.len() + json_pad;
    let include_bin = !bin.is_empty();
    let total = 12 + 8 + json_len + usize::from(include_bin) * (8 + bin.len() + bin_pad);
    let mut out = Vec::with_capacity(total);
    out.extend(b"glTF");
    out.extend(2_u32.to_le_bytes());
    // `total` fits a GLB length: fixtures are a few kilobytes.
    #[allow(clippy::cast_possible_truncation)]
    out.extend((total as u32).to_le_bytes());
    #[allow(clippy::cast_possible_truncation)]
    out.extend((json_len as u32).to_le_bytes());
    out.extend(0x4E4F_534A_u32.to_le_bytes());
    out.extend(json);
    out.extend(std::iter::repeat_n(b' ', json_pad));
    if include_bin {
        #[allow(clippy::cast_possible_truncation)]
        out.extend(((bin.len() + bin_pad) as u32).to_le_bytes());
        out.extend(0x004E_4942_u32.to_le_bytes());
        out.extend(bin);
        out.extend(std::iter::repeat_n(0, bin_pad));
    }
    out
}

/// Six uniquely coloured faces of a cube from −1 to 1, plus the BIN payload.
///
/// Face colours are +Z red, −Z green, +X blue, −X yellow, +Y magenta, −Y cyan.
#[must_use]
pub fn cube_bin() -> Vec<u8> {
    let faces: [([f32; 3], [f32; 3]); 6] = [
        ([0.0, 0.0, 1.0], [1.0, 0.0, 0.0]),
        ([0.0, 0.0, -1.0], [0.0, 1.0, 0.0]),
        ([1.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
        ([-1.0, 0.0, 0.0], [1.0, 1.0, 0.0]),
        ([0.0, 1.0, 0.0], [1.0, 0.0, 1.0]),
        ([0.0, -1.0, 0.0], [0.0, 1.0, 1.0]),
    ];
    let mut positions = Vec::new();
    let mut colors = Vec::new();
    for (normal, color) in faces {
        for position in face(normal) {
            positions.extend(position.into_iter().flat_map(f32::to_le_bytes));
            colors.extend(color.into_iter().flat_map(f32::to_le_bytes));
        }
    }
    positions.extend(colors);
    positions
}

fn face(normal: [f32; 3]) -> [[f32; 3]; 6] {
    let (mut tangent, mut bitangent) = if normal[2].abs() > 0.5 {
        ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0])
    } else if normal[0].abs() > 0.5 {
        ([0.0, 0.0, 1.0], [0.0, 1.0, 0.0])
    } else {
        ([1.0, 0.0, 0.0], [0.0, 0.0, 1.0])
    };
    let facing = [
        tangent[1] * bitangent[2] - tangent[2] * bitangent[1],
        tangent[2] * bitangent[0] - tangent[0] * bitangent[2],
        tangent[0] * bitangent[1] - tangent[1] * bitangent[0],
    ];
    if facing[0] * normal[0] + facing[1] * normal[1] + facing[2] * normal[2] < 0.0 {
        std::mem::swap(&mut tangent, &mut bitangent);
    }
    let corner = |su: f32, sv: f32| {
        [
            normal[0] + tangent[0] * su + bitangent[0] * sv,
            normal[1] + tangent[1] * su + bitangent[1] * sv,
            normal[2] + tangent[2] * su + bitangent[2] * sv,
        ]
    };
    let (a, b, c, d) = (
        corner(-1.0, -1.0),
        corner(1.0, -1.0),
        corner(1.0, 1.0),
        corner(-1.0, 1.0),
    );
    [a, b, c, a, c, d]
}

fn cube_json(buffer: Value) -> Value {
    json!({
        "asset": {"version": "2.0", "generator": "leafturn-scene-fixture"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0}],
        "meshes": [{
            "primitives": [{
                "attributes": {"POSITION": 0, "COLOR_0": 1},
                "mode": 4
            }]
        }],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 36, "type": "VEC3"},
            {"bufferView": 1, "componentType": 5126, "count": 36, "type": "VEC3"}
        ],
        "bufferViews": [
            {"buffer": 0, "byteOffset": 0, "byteLength": 432},
            {"buffer": 0, "byteOffset": 432, "byteLength": 432}
        ],
        "buffers": [buffer]
    })
}

/// A GLB cube with per-face colours.
#[must_use]
pub fn cube_glb() -> Vec<u8> {
    let bin = cube_bin();
    let json = cube_json(json!({"byteLength": bin.len()}));
    glb(&json.to_string(), &bin)
}

/// A glTF document whose buffer lives in `cube.bin`.
#[must_use]
pub fn cube_gltf() -> (Vec<u8>, Vec<u8>) {
    cube_gltf_with_uri("cube.bin")
}

/// A glTF document whose buffer references `uri`.
#[must_use]
pub fn cube_gltf_with_uri(uri: &str) -> (Vec<u8>, Vec<u8>) {
    let bin = cube_bin();
    let json = cube_json(json!({"uri": uri, "byteLength": bin.len()}));
    (json.to_string().into_bytes(), bin)
}

/// A glTF document whose buffer is inline via a `data:` URI (exceeding 1024 chars).
#[must_use]
pub fn cube_data_uri_gltf() -> Vec<u8> {
    let bin = cube_bin();
    let uri = format!(
        "data:application/octet-stream;base64,{}",
        encode_base64(&bin)
    );
    cube_json(json!({"uri": uri, "byteLength": bin.len()}))
        .to_string()
        .into_bytes()
}

/// A glTF document referencing an external image URI alongside `cube.bin`.
#[must_use]
pub fn cube_gltf_with_image_uri(image_uri: &str) -> (Vec<u8>, Vec<u8>) {
    let bin = cube_bin();
    let mut json = cube_json(json!({"uri": "cube.bin", "byteLength": bin.len()}));
    json["images"] = json!([{"uri": image_uri}]);
    (json.to_string().into_bytes(), bin)
}

/// Two parent nodes sharing one child node (a non-tree diamond DAG).
#[must_use]
pub fn diamond_dag_glb() -> Vec<u8> {
    let bin = cube_bin();
    let mut json = cube_json(json!({"byteLength": bin.len()}));
    json["nodes"] = json!([
        {"children": [1, 2]},
        {"children": [3]},
        {"children": [3]},
        {"mesh": 0}
    ]);
    json["scenes"] = json!([{"nodes": [0]}]);
    glb(&json.to_string(), &bin)
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map_or(0, u32::from);
        let b2 = chunk.get(2).copied().map_or(0, u32::from);
        let bits = (b0 << 16) | (b1 << 8) | b2;
        out.push(char::from(TABLE[((bits >> 18) & 0x3f) as usize]));
        out.push(char::from(TABLE[((bits >> 12) & 0x3f) as usize]));
        if chunk.len() > 1 {
            out.push(char::from(TABLE[((bits >> 6) & 0x3f) as usize]));
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(char::from(TABLE[(bits & 0x3f) as usize]));
        } else {
            out.push('=');
        }
    }
    out
}

/// The cube GLB with one position replaced by a quiet NaN.
#[must_use]
pub fn nan_glb() -> Vec<u8> {
    let mut bin = cube_bin();
    bin[..4].copy_from_slice(&f32::NAN.to_le_bytes());
    let json = cube_json(json!({"byteLength": bin.len()}));
    glb(&json.to_string(), &bin)
}

/// The cube with a node scale that does not fit the transform budget.
#[must_use]
pub fn huge_scale_glb() -> Vec<u8> {
    let bin = cube_bin();
    let mut json = cube_json(json!({"byteLength": bin.len()}));
    json["nodes"] = json!([{"mesh": 0, "scale": [1.0e20, 1.0, 1.0]}]);
    glb(&json.to_string(), &bin)
}

/// Two nodes that parent each other.
#[must_use]
pub fn cyclic_glb() -> Vec<u8> {
    let bin = cube_bin();
    let mut json = cube_json(json!({"byteLength": bin.len()}));
    json["nodes"] = json!([
        {"mesh": 0, "children": [1]},
        {"children": [0]}
    ]);
    json["scenes"] = json!([{"nodes": [0]}]);
    glb(&json.to_string(), &bin)
}

/// A one-triangle GLB that uses 16-bit indices and a material colour.
#[must_use]
pub fn indexed_triangle_glb() -> Vec<u8> {
    let mut bin = Vec::new();
    for position in [[0.0_f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
        bin.extend(position.into_iter().flat_map(f32::to_le_bytes));
    }
    for index in [0_u16, 1, 2] {
        bin.extend(index.to_le_bytes());
    }
    let json = json!({
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0}],
        "materials": [{"pbrMetallicRoughness": {"baseColorFactor": [1.0, 0.0, 0.0, 1.0]}}],
        "meshes": [{
            "primitives": [{
                "attributes": {"POSITION": 0},
                "indices": 1,
                "material": 0,
                "mode": 4
            }]
        }],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"},
            {"bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR"}
        ],
        "bufferViews": [
            {"buffer": 0, "byteOffset": 0, "byteLength": 36},
            {"buffer": 0, "byteOffset": 36, "byteLength": 6}
        ],
        "buffers": [{"byteLength": bin.len()}]
    });
    glb(&json.to_string(), &bin)
}

/// One large triangle drawn `count` times through 16-bit indices: a small
/// file whose draw tests the same screen pixels over and over.
#[must_use]
pub fn stacked_triangle_glb(count: usize) -> Vec<u8> {
    let mut bin = Vec::new();
    for position in [[-1.0_f32, -1.0, 0.0], [1.0, -1.0, 0.0], [0.0, 1.0, 0.0]] {
        bin.extend(position.into_iter().flat_map(f32::to_le_bytes));
    }
    for _ in 0..count {
        for index in [0_u16, 1, 2] {
            bin.extend(index.to_le_bytes());
        }
    }
    let json = json!({
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0}],
        "meshes": [{
            "primitives": [{"attributes": {"POSITION": 0}, "indices": 1, "mode": 4}]
        }],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"},
            {"bufferView": 1, "componentType": 5123, "count": count * 3, "type": "SCALAR"}
        ],
        "bufferViews": [
            {"buffer": 0, "byteOffset": 0, "byteLength": 36},
            {"buffer": 0, "byteOffset": 36, "byteLength": count * 6}
        ],
        "buffers": [{"byteLength": bin.len()}]
    });
    glb(&json.to_string(), &bin)
}
