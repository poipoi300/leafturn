//! Column-major 4×4 matrices and the small vector algebra the rasterizer needs.
//!
//! glTF stores transforms column-major, and the same layout is uploaded as a
//! wgpu uniform, so one implementation serves the parser, the CPU rasterizer
//! and the GPU path.

/// A column-major 4×4 matrix.
#[derive(Clone, Copy, Debug)]
pub struct Mat4(pub [f32; 16]);

pub fn identity() -> Mat4 {
    Mat4([
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ])
}

pub fn mul(left: &Mat4, right: &Mat4) -> Mat4 {
    let mut out = [0.0; 16];
    for column in 0..4 {
        for row in 0..4 {
            let mut sum = 0.0;
            for k in 0..4 {
                sum += left.0[k * 4 + row] * right.0[column * 4 + k];
            }
            out[column * 4 + row] = sum;
        }
    }
    Mat4(out)
}

/// Transforms a point, appending the homogeneous 1.
pub fn transform_point(matrix: &Mat4, point: [f32; 3]) -> [f32; 4] {
    let mut out = [matrix.0[12], matrix.0[13], matrix.0[14], matrix.0[15]];
    for column in 0..3 {
        for row in 0..4 {
            out[row] += matrix.0[column * 4 + row] * point[column];
        }
    }
    out
}

pub fn add(left: [f32; 3], right: [f32; 3]) -> [f32; 3] {
    [left[0] + right[0], left[1] + right[1], left[2] + right[2]]
}

pub fn sub(left: [f32; 3], right: [f32; 3]) -> [f32; 3] {
    [left[0] - right[0], left[1] - right[1], left[2] - right[2]]
}

pub fn scale(vector: [f32; 3], factor: f32) -> [f32; 3] {
    [vector[0] * factor, vector[1] * factor, vector[2] * factor]
}

pub fn dot(left: [f32; 3], right: [f32; 3]) -> f32 {
    left[0] * right[0] + left[1] * right[1] + left[2] * right[2]
}

pub fn cross(left: [f32; 3], right: [f32; 3]) -> [f32; 3] {
    [
        left[1] * right[2] - left[2] * right[1],
        left[2] * right[0] - left[0] * right[2],
        left[0] * right[1] - left[1] * right[0],
    ]
}

pub fn length(vector: [f32; 3]) -> f32 {
    dot(vector, vector).sqrt()
}

pub fn normalize(vector: [f32; 3]) -> [f32; 3] {
    let len = length(vector);
    if len < 1.0e-12 {
        [0.0, 1.0, 0.0]
    } else {
        scale(vector, 1.0 / len)
    }
}

/// Right-handed look-at. The camera looks down its local −Z.
pub fn look_at(eye: [f32; 3], center: [f32; 3], up: [f32; 3]) -> Mat4 {
    let forward = normalize(sub(center, eye));
    let mut side = cross(forward, up);
    if length(side) < 1.0e-6 {
        side = cross(forward, [1.0, 0.0, 0.0]);
    }
    let side = normalize(side);
    let up = cross(side, forward);
    Mat4([
        side[0],
        up[0],
        -forward[0],
        0.0,
        side[1],
        up[1],
        -forward[1],
        0.0,
        side[2],
        up[2],
        -forward[2],
        0.0,
        -dot(side, eye),
        -dot(up, eye),
        dot(forward, eye),
        1.0,
    ])
}

/// Perspective with WebGPU clip space: x and y in −w..w, z in 0..w.
pub fn perspective(fovy: f32, aspect: f32, near: f32, far: f32) -> Mat4 {
    let focal = 1.0 / (fovy * 0.5).tan();
    let span = near - far;
    Mat4([
        focal / aspect,
        0.0,
        0.0,
        0.0,
        0.0,
        focal,
        0.0,
        0.0,
        0.0,
        0.0,
        far / span,
        -1.0,
        0.0,
        0.0,
        near * far / span,
        0.0,
    ])
}

/// Column 0 of a look-at matrix is the camera's right axis in world space.
pub fn right_axis(view: &Mat4) -> [f32; 3] {
    normalize([view.0[0], view.0[4], view.0[8]])
}
