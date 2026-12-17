//! Page and view image export through the shared CPU compositor.
//!
//! Exported PNG, JPEG and WebP images render through [`crate::compose::compose`]
//! so rotation, flips, resampling, background matting and active pixel effects
//! match the reader's reference compositor. File writes use atomic sibling
//! temporary files (`create_new`, `sync_all`, race-free placement) and sanitise
//! every filename template token against path traversal, NUL bytes, control
//! characters and Windows reserved device names.

use std::{
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use image::{
    ExtendedColorType, ImageEncoder as _,
    codecs::{jpeg::JpegEncoder, png::PngEncoder, webp::WebPEncoder},
};
use lt_core::{
    archive_name::sanitize_export_path,
    geom::{Affine, Rect},
    view_transform::rotation,
};

use crate::{
    compose::{Composition, Filter, compose},
    image::{Bgra8Image, byte_len},
    source::oriented_bgra,
    srgb,
};

/// Default JPEG quality level, matching NeeView's `ExportImageParameter.QualityLevel`.
pub const DEFAULT_QUALITY: u8 = 80;

/// Maximum composited BGRA8 export buffer size (256 MiB = 64 Mpx).
pub const MAX_EXPORT_BYTES: usize = 256 * 1024 * 1024;

/// Maximum collision-avoidance suffixes tried under [`OverwritePolicy::AutoNumber`].
const MAX_COLLISION_ATTEMPTS: usize = 10_000;

/// Monotonic counter so sibling temp names stay distinct across threads in one process.
static TEMP_SERIAL: AtomicU64 = AtomicU64::new(1);

/// Output image encoding for page or view export.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExportFormat {
    /// Lossless PNG (`RGBA8` when transparent background is kept, opaque otherwise).
    #[default]
    Png,
    /// Baseline JPEG (`RGB8`, quality clamped to `1..=100`, alpha flattened on matte).
    Jpeg {
        /// Quality in `1..=100` (default [`DEFAULT_QUALITY`]).
        quality: u8,
    },
    /// WebP image encoding.
    ///
    /// Uses the workspace's pure-Rust `image-webp` VP8L lossless encoder so no
    /// native C library is required; `lossless` and `quality` remain part of
    /// the configuration contract.
    WebP {
        /// Whether lossless encoding was requested.
        lossless: bool,
        /// Requested quality in `1..=100` when `lossless` is `false`.
        quality: u8,
    },
}

impl ExportFormat {
    /// Lowercase file extension without a leading dot.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg { .. } => "jpg",
            Self::WebP { .. } => "webp",
        }
    }

    /// JPEG format with NeeView's default quality.
    #[must_use]
    pub const fn jpeg(quality: u8) -> Self {
        Self::Jpeg { quality }
    }

    /// Lossless WebP format.
    #[must_use]
    pub const fn webp_lossless() -> Self {
        Self::WebP {
            lossless: true,
            quality: 100,
        }
    }
}

/// What to do when the rendered destination filename already exists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OverwritePolicy {
    /// Refuse to overwrite and leave the existing file untouched.
    #[default]
    FailIfExists,
    /// Pick a sibling suffixed ` (1)`, ` (2)`, … until an unused name is found.
    AutoNumber,
    /// Atomically replace the existing regular file.
    Overwrite,
}

/// View orientation, flips, scaling and background options applied during export.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExportTransform {
    /// Clockwise rotation in degrees (cardinal turns use exact integer maps).
    pub rotation_degrees: f64,
    /// Mirror horizontally before rotation.
    pub flip_horizontal: bool,
    /// Mirror vertically before rotation.
    pub flip_vertical: bool,
    /// Uniform output scale factor (`> 0.0`, default `1.0`).
    pub scale: f64,
    /// Reconstruction filter passed to the shared CPU compositor.
    pub filter: Filter,
    /// Background matte in straight BGRA8.
    ///
    /// Defaults to transparent `[0, 0, 0, 0]` for PNG/WebP. JPEG always flattens
    /// transparency onto this matte (falling back to opaque white when alpha is 0).
    pub background: [u8; 4],
}

impl Default for ExportTransform {
    fn default() -> Self {
        Self {
            rotation_degrees: 0.0,
            flip_horizontal: false,
            flip_vertical: false,
            scale: 1.0,
            filter: Filter::Bilinear,
            background: [0, 0, 0, 0],
        }
    }
}

/// Configuration for exporting one page or composited view.
#[derive(Clone, Debug, PartialEq)]
pub struct ExportOptions {
    /// Target file format and encoding options.
    pub format: ExportFormat,
    /// Geometric transform and background matte.
    pub transform: ExportTransform,
    /// Collision behaviour when writing to disk.
    pub overwrite: OverwritePolicy,
    /// Worker thread count for CPU composition.
    pub threads: NonZeroUsize,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: ExportFormat::Png,
            transform: ExportTransform::default(),
            overwrite: OverwritePolicy::FailIfExists,
            threads: NonZeroUsize::MIN,
        }
    }
}

/// Active pixel transform hook shared with the effect graph.
///
/// Implementations mutate composited straight BGRA8 pixels in place before
/// format encoding or printing.
pub trait PixelEffect {
    /// Applies the effect to `image` in place.
    fn apply(&self, image: &mut Bgra8Image);
}

impl<F> PixelEffect for F
where
    F: Fn(&mut Bgra8Image),
{
    fn apply(&self, image: &mut Bgra8Image) {
        self(image);
    }
}

/// Values substituted into an [`ExportTemplate`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportNameContext<'a> {
    /// Book stem or title for `{book}`.
    pub book: &'a str,
    /// Page stem or leaf name for `{page}`.
    pub page: &'a str,
    /// 1-based page index for `{index}`.
    pub index: usize,
    /// Output format supplying `{ext}`.
    pub format: ExportFormat,
}

/// Safe filename template supporting `{book}`, `{page}`, `{index}` and `{ext}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportTemplate {
    pattern: String,
}

impl Default for ExportTemplate {
    fn default() -> Self {
        Self::new("{book}_{page}_{index}.{ext}")
    }
}

impl ExportTemplate {
    /// Creates a template from `pattern`.
    #[must_use]
    pub fn new(pattern: impl Into<String>) -> Self {
        Self {
            pattern: pattern.into(),
        }
    }

    /// The raw template string.
    #[must_use]
    pub fn pattern(&self) -> &str {
        &self.pattern
    }

    /// Expands tokens and returns a single platform-safe leaf filename.
    ///
    /// Guarantees that the returned string contains no path separators, no
    /// `..`, no NUL or control characters, no Windows reserved device names,
    /// and is at most 255 UTF-8 bytes.
    ///
    /// # Errors
    ///
    /// Returns [`ExportError::InvalidTemplate`] if the template contains a NUL
    /// byte or yields an empty filename.
    pub fn render_filename(&self, ctx: &ExportNameContext<'_>) -> Result<String, ExportError> {
        if self.pattern.contains('\0') {
            return Err(ExportError::InvalidTemplate(
                "filename template contains a NUL byte".into(),
            ));
        }
        let book = sanitize_token_value(ctx.book);
        let page = sanitize_token_value(ctx.page);
        let index = ctx.index.to_string();
        let ext = ctx.format.extension();

        let expanded = expand_tokens(&self.pattern, &book, &page, &index, ext);
        let leaf = sanitize_leaf_filename(&expanded)?;
        Ok(ensure_extension(leaf, ext))
    }
}

/// Why an image export failed.
#[derive(Debug)]
pub enum ExportError {
    /// The input image has zero width or height.
    EmptyImage,
    /// The transform contains non-finite or non-positive parameters.
    InvalidTransform(&'static str),
    /// Output image dimensions exceed [`MAX_EXPORT_BYTES`].
    ImageTooLarge {
        /// Requested output width in pixels.
        width: u32,
        /// Requested output height in pixels.
        height: u32,
        /// Required BGRA8 bytes (`u64::MAX` on overflow).
        bytes: u64,
        /// Configured byte ceiling.
        limit: usize,
    },
    /// A requested format option is not supported by the active encoder.
    Unsupported(&'static str),
    /// The filename template is unusable.
    InvalidTemplate(String),
    /// The destination path already exists and overwrite is disabled.
    AlreadyExists(PathBuf),
    /// Too many numbered siblings already exist.
    CollisionLimitExceeded(PathBuf),
    /// The destination is a symlink or directory, which export refuses to overwrite.
    UnsafeDestination(PathBuf),
    /// Encoding the output image failed.
    Encode(image::ImageError),
    /// Filesystem IO failed.
    Io(io::Error),
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyImage => f.write_str("cannot export an empty image"),
            Self::InvalidTransform(reason) => write!(f, "invalid export transform: {reason}"),
            Self::ImageTooLarge {
                width,
                height,
                bytes,
                limit,
            } => write!(
                f,
                "export image {width}x{height} needs {bytes} bytes, over the {limit}-byte limit"
            ),
            Self::Unsupported(reason) => write!(f, "unsupported export option: {reason}"),
            Self::InvalidTemplate(reason) => {
                write!(f, "invalid export filename template: {reason}")
            }
            Self::AlreadyExists(path) => {
                write!(f, "export destination already exists: {}", path.display())
            }
            Self::CollisionLimitExceeded(path) => {
                write!(
                    f,
                    "could not pick an unused export filename near {}",
                    path.display()
                )
            }
            Self::UnsafeDestination(path) => {
                write!(
                    f,
                    "refusing to export over a symlink or directory: {}",
                    path.display()
                )
            }
            Self::Encode(err) => write!(f, "image export encoding failed: {err}"),
            Self::Io(err) => write!(f, "image export IO failed: {err}"),
        }
    }
}

impl std::error::Error for ExportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Encode(err) => Some(err),
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for ExportError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// The rendered pixels and encoded bytes produced by an export operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportedImage {
    /// Composited straight BGRA8 pixels after transform and active effects.
    pub pixels: Bgra8Image,
    /// Encoded PNG, JPEG or WebP bytes.
    pub bytes: Vec<u8>,
    /// Output format used.
    pub format: ExportFormat,
}

/// Renders `source` through the shared CPU compositor with `transform` and an
/// optional active `effect`.
///
/// # Errors
///
/// Fails with [`ExportError::EmptyImage`] when `source` has zero area or
/// [`ExportError::InvalidTransform`] when `scale` or `rotation_degrees` is not
/// valid.
pub fn render_export_pixels(
    source: &Bgra8Image,
    transform: &ExportTransform,
    effect: Option<&dyn PixelEffect>,
    threads: NonZeroUsize,
) -> Result<Bgra8Image, ExportError> {
    if source.width() == 0 || source.height() == 0 {
        return Err(ExportError::EmptyImage);
    }
    if !transform.scale.is_finite() || transform.scale <= 0.0 {
        return Err(ExportError::InvalidTransform(
            "scale must be finite and positive",
        ));
    }
    if !transform.rotation_degrees.is_finite() {
        return Err(ExportError::InvalidTransform(
            "rotation_degrees must be finite",
        ));
    }

    let sw = f64::from(source.width());
    let sh = f64::from(source.height());
    let sx = if transform.flip_horizontal { -1.0 } else { 1.0 };
    let sy = if transform.flip_vertical { -1.0 } else { 1.0 };

    let linear = Affine::scale(sx, sy)
        .then(rotation(transform.rotation_degrees))
        .then(Affine::scale(transform.scale, transform.scale));

    let centered = Affine::translate(-sw * 0.5, -sh * 0.5).then(linear);
    let bounds = centered.map_rect_bounds(&Rect::from_size(sw, sh));
    let out_w = positive_dim(bounds.width())?;
    let out_h = positive_dim(bounds.height())?;
    check_export_buffer_budget(out_w, out_h)?;

    let source_to_output = centered.then(Affine::translate(
        f64::from(out_w) * 0.5,
        f64::from(out_h) * 0.5,
    ));
    let device_to_level = source_to_output
        .invert()
        .ok_or(ExportError::InvalidTransform("transform is not invertible"))?;

    let mut out = Bgra8Image::filled(out_w, out_h, transform.background);
    let job = Composition {
        device_to_level,
        filter: transform.filter,
        background: transform.background,
    };
    compose(&mut out, source, &job, threads);
    if let Some(effect) = effect {
        effect.apply(&mut out);
    }
    Ok(out)
}

/// Encodes already-composited BGRA8 pixels to `format`.
///
/// For JPEG, transparent pixels are flattened onto `jpeg_matte` (using opaque
/// white when `jpeg_matte[3] == 0`) in premultiplied linear light.
///
/// # Errors
///
/// Fails with [`ExportError::EmptyImage`] if `image` has zero area or
/// [`ExportError::Encode`] if the underlying encoder rejects the buffer.
pub fn encode_image(
    image: &Bgra8Image,
    format: ExportFormat,
    jpeg_matte: [u8; 4],
) -> Result<Vec<u8>, ExportError> {
    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 {
        return Err(ExportError::EmptyImage);
    }
    let mut bytes = Vec::new();
    match format {
        ExportFormat::Png => {
            let rgba = bgra_to_rgba(image);
            PngEncoder::new(&mut bytes)
                .write_image(&rgba, width, height, ExtendedColorType::Rgba8)
                .map_err(ExportError::Encode)?;
        }
        ExportFormat::Jpeg { quality } => {
            let matte = if jpeg_matte[3] == 0 {
                [255, 255, 255, 255]
            } else {
                jpeg_matte
            };
            let rgb = bgra_to_opaque_rgb(image, matte);
            let quality = quality.clamp(1, 100);
            JpegEncoder::new_with_quality(&mut bytes, quality)
                .encode(&rgb, width, height, ExtendedColorType::Rgb8)
                .map_err(ExportError::Encode)?;
        }
        ExportFormat::WebP {
            lossless: false, ..
        } => {
            return Err(ExportError::Unsupported(
                "lossy WebP encoding is not supported by the pure-Rust image-webp backend; set lossless: true",
            ));
        }
        ExportFormat::WebP { lossless: true, .. } => {
            let rgba = bgra_to_rgba(image);
            WebPEncoder::new_lossless(&mut bytes)
                .encode(&rgba, width, height, ExtendedColorType::Rgba8)
                .map_err(ExportError::Encode)?;
        }
    }
    Ok(bytes)
}

/// Renders and encodes a BGRA8 image in memory.
///
/// # Errors
///
/// Returns any transform, composition or encoding error.
pub fn export_bgra(
    source: &Bgra8Image,
    options: &ExportOptions,
    effect: Option<&dyn PixelEffect>,
) -> Result<ExportedImage, ExportError> {
    let pixels = render_export_pixels(source, &options.transform, effect, options.threads)?;
    let bytes = encode_image(&pixels, options.format, options.transform.background)?;
    Ok(ExportedImage {
        pixels,
        bytes,
        format: options.format,
    })
}

/// Applies EXIF `orientation` to raw RGBA8 pixels, then renders and encodes the
/// image according to `options`.
///
/// # Errors
///
/// Returns [`ExportError::EmptyImage`] when dimensions are zero or
/// [`ExportError::InvalidTransform`] when the pixel buffer length disagrees
/// with `width * height * 4`.
pub fn export_rgba(
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    orientation: u8,
    options: &ExportOptions,
    effect: Option<&dyn PixelEffect>,
) -> Result<ExportedImage, ExportError> {
    if width == 0 || height == 0 {
        return Err(ExportError::EmptyImage);
    }
    if rgba.len() != byte_len(width, height) {
        return Err(ExportError::InvalidTransform(
            "RGBA pixel buffer length does not match dimensions",
        ));
    }
    let oriented = oriented_bgra(width, height, rgba, orientation);
    export_bgra(&oriented, options, effect)
}

/// Exports `source` atomically into `directory` using `template` and `name_ctx`.
///
/// Returns the final written file path together with the rendered image.
///
/// # Errors
///
/// Returns template, encoding, collision or filesystem errors. Existing files
/// are never clobbered unless [`OverwritePolicy::Overwrite`] is selected.
pub fn export_bgra_to_dir(
    source: &Bgra8Image,
    directory: &Path,
    template: &ExportTemplate,
    name_ctx: &ExportNameContext<'_>,
    options: &ExportOptions,
    effect: Option<&dyn PixelEffect>,
) -> Result<(PathBuf, ExportedImage), ExportError> {
    let mut name_ctx = name_ctx.clone();
    name_ctx.format = options.format;
    let filename = template.render_filename(&name_ctx)?;
    let exported = export_bgra(source, options, effect)?;
    let written = write_file_atomic(directory, &filename, &exported.bytes, options.overwrite)?;
    Ok((written, exported))
}

/// Writes `bytes` into `directory/filename` via a sibling temporary file
/// (`create_new`, `sync_all`, atomic placement).
///
/// # Errors
///
/// Refuses symlinks and directories, enforces `overwrite`, and cleans up the
/// sibling temp file on any failure.
pub fn write_file_atomic(
    directory: &Path,
    filename: &str,
    bytes: &[u8],
    overwrite: OverwritePolicy,
) -> Result<PathBuf, ExportError> {
    let leaf = sanitize_leaf_filename(filename)?;
    let temp = SiblingTempFile::create_and_sync(directory, &leaf, bytes)?;

    match overwrite {
        OverwritePolicy::FailIfExists => {
            let dest = directory.join(&leaf);
            place_new_destination(temp, dest, directory, bytes)
        }
        OverwritePolicy::AutoNumber => {
            let (stem, ext) = split_leaf_extension(&leaf);
            for attempt in 0..=MAX_COLLISION_ATTEMPTS {
                let candidate_name = if attempt == 0 {
                    leaf.clone()
                } else {
                    numbered_leaf(stem, ext, attempt)
                };
                let candidate = directory.join(&candidate_name);
                if candidate.symlink_metadata().is_ok() {
                    continue;
                }
                match try_place_no_clobber(&temp, &candidate, bytes) {
                    Ok(true) => {
                        temp.cleanup_after_link();
                        sync_parent_dir(directory);
                        return Ok(candidate);
                    }
                    Ok(false) => continue,
                    Err(err) => return Err(err),
                }
            }
            Err(ExportError::CollisionLimitExceeded(directory.join(&leaf)))
        }
        OverwritePolicy::Overwrite => {
            let dest = directory.join(&leaf);
            reject_unsafe_target(&dest)?;
            temp.rename_into(&dest)?;
            sync_parent_dir(directory);
            Ok(dest)
        }
    }
}

/// Writes an image to the exact new destination selected in a save dialog.
///
/// # Errors
///
/// Refuses an existing destination and reports staging or placement failures.
pub fn write_selected_file_atomic(
    destination: PathBuf,
    bytes: &[u8],
) -> Result<PathBuf, ExportError> {
    let directory = destination
        .parent()
        .filter(|path| destination.file_name().is_some() && !path.as_os_str().is_empty())
        .ok_or_else(|| ExportError::UnsafeDestination(destination.clone()))?
        .to_path_buf();
    let temp = SiblingTempFile::create_and_sync(&directory, "image", bytes)?;
    place_new_destination(temp, destination, &directory, bytes)
}

fn place_new_destination(
    temp: SiblingTempFile,
    destination: PathBuf,
    directory: &Path,
    bytes: &[u8],
) -> Result<PathBuf, ExportError> {
    reject_unsafe_target(&destination)?;
    place_without_clobber(temp, &destination, bytes)?;
    sync_parent_dir(directory);
    Ok(destination)
}

struct SiblingTempFile {
    path: PathBuf,
    // Keep the `create_new` file descriptor open until placement so the
    // temporary path cannot be silently replaced while we hold it.
    file: Option<File>,
    armed: bool,
}

impl SiblingTempFile {
    fn create_and_sync(directory: &Path, leaf: &str, bytes: &[u8]) -> Result<Self, ExportError> {
        let pid = std::process::id();
        for _ in 0..64 {
            let serial = TEMP_SERIAL.fetch_add(1, Ordering::Relaxed);
            let stem_prefix: String = leaf.chars().take(16).collect();
            let temp_name = format!(".lt-export-{pid}-{serial:016x}-{stem_prefix}.tmp");
            let path = directory.join(temp_name);
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            match options.open(&path) {
                Ok(mut file) => {
                    let mut guard = Self {
                        path,
                        file: None,
                        armed: true,
                    };
                    file.write_all(bytes)?;
                    file.sync_all()?;
                    guard.file = Some(file);
                    return Ok(guard);
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(ExportError::Io(err)),
            }
        }
        Err(ExportError::Io(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate unique export temporary file",
        )))
    }

    fn verify_same_inode(&self) -> Result<(), ExportError> {
        #[cfg(unix)]
        if let Some(file) = &self.file {
            use std::os::unix::fs::MetadataExt as _;
            let fd_meta = file.metadata()?;
            let path_meta = fs::symlink_metadata(&self.path)?;
            if path_meta.file_type().is_symlink()
                || path_meta.dev() != fd_meta.dev()
                || path_meta.ino() != fd_meta.ino()
            {
                return Err(ExportError::UnsafeDestination(self.path.clone()));
            }
        }
        Ok(())
    }

    fn rename_into(mut self, dest: &Path) -> Result<(), ExportError> {
        self.verify_same_inode()?;
        // Release the handle before rename so Windows can move the file cleanly.
        self.file.take();
        fs::rename(&self.path, dest)?;
        self.armed = false;
        Ok(())
    }

    fn cleanup_after_link(mut self) {
        self.file.take();
        let _ = fs::remove_file(&self.path);
        self.armed = false;
    }
}

impl Drop for SiblingTempFile {
    fn drop(&mut self) {
        self.file.take();
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn reject_unsafe_target(dest: &Path) -> Result<(), ExportError> {
    match fs::symlink_metadata(dest) {
        Ok(meta) if meta.file_type().is_symlink() || meta.is_dir() => {
            Err(ExportError::UnsafeDestination(dest.to_path_buf()))
        }
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(ExportError::Io(err)),
    }
}

fn place_without_clobber(
    temp: SiblingTempFile,
    dest: &Path,
    bytes: &[u8],
) -> Result<(), ExportError> {
    if try_place_no_clobber(&temp, dest, bytes)? {
        temp.cleanup_after_link();
        Ok(())
    } else {
        Err(ExportError::AlreadyExists(dest.to_path_buf()))
    }
}

/// Atomically links `temp` into `dest` without clobbering. When the filesystem
/// does not support hard links, falls back to exclusive `create_new` creation
/// directly on `dest` rather than renaming over an unowned path.
///
/// Returns `Ok(true)` if placed, `Ok(false)` if `dest` already exists.
fn try_place_no_clobber(
    temp: &SiblingTempFile,
    dest: &Path,
    bytes: &[u8],
) -> Result<bool, ExportError> {
    temp.verify_same_inode()?;
    match fs::hard_link(&temp.path, dest) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(err) if err.kind() == io::ErrorKind::Unsupported => write_exclusive_direct(dest, bytes),
        Err(err) => Err(ExportError::Io(err)),
    }
}

/// Exclusive `O_CREAT | O_EXCL` fallback when hard links are unsupported:
/// never follows symlinks and never clobbers an existing file.
fn write_exclusive_direct(dest: &Path, bytes: &[u8]) -> Result<bool, ExportError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    match options.open(dest) {
        Ok(mut file) => {
            if let Err(err) = file.write_all(bytes).and_then(|()| file.sync_all()) {
                drop(file);
                let _ = fs::remove_file(dest);
                return Err(ExportError::Io(err));
            }
            Ok(true)
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(err) => Err(ExportError::Io(err)),
    }
}

/// Checks the shared composited export pixel budget before allocating.
///
/// # Errors
///
/// Returns an error when the BGRA buffer exceeds the limit.
pub fn check_export_buffer_budget(width: u32, height: u32) -> Result<(), ExportError> {
    let bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(4))
        .unwrap_or(u64::MAX);
    if bytes > MAX_EXPORT_BYTES as u64 {
        return Err(ExportError::ImageTooLarge {
            width,
            height,
            bytes,
            limit: MAX_EXPORT_BYTES,
        });
    }
    Ok(())
}

fn sync_parent_dir(directory: &Path) {
    #[cfg(unix)]
    if let Ok(dir) = File::open(directory) {
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = directory;
}

fn positive_dim(value: f64) -> Result<u32, ExportError> {
    if !value.is_finite() || value <= 0.0 || value > f64::from(u32::MAX) {
        return Err(ExportError::InvalidTransform(
            "output image dimensions are out of range",
        ));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let pixels = value.ceil().max(1.0) as u32;
    Ok(pixels)
}

fn bgra_to_rgba(image: &Bgra8Image) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(image.as_bytes().len());
    for pixel in image.as_bytes().as_chunks::<4>().0 {
        rgba.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
    }
    rgba
}

fn bgra_to_opaque_rgb(image: &Bgra8Image, matte: [u8; 4]) -> Vec<u8> {
    let matte_linear = [
        srgb::decode(matte[2]),
        srgb::decode(matte[1]),
        srgb::decode(matte[0]),
    ];
    let mut rgb = Vec::with_capacity(image.as_bytes().len() / 4 * 3);
    for pixel in image.as_bytes().as_chunks::<4>().0 {
        if pixel[3] == 255 {
            rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        } else {
            let alpha = f32::from(pixel[3]) / 255.0;
            let cover = 1.0 - alpha;
            let r = srgb::decode(pixel[2]) * alpha + matte_linear[0] * cover;
            let g = srgb::decode(pixel[1]) * alpha + matte_linear[1] * cover;
            let b = srgb::decode(pixel[0]) * alpha + matte_linear[2] * cover;
            rgb.extend_from_slice(&[
                srgb::encode(r.clamp(0.0, 1.0)),
                srgb::encode(g.clamp(0.0, 1.0)),
                srgb::encode(b.clamp(0.0, 1.0)),
            ]);
        }
    }
    rgb
}

fn expand_tokens(pattern: &str, book: &str, page: &str, index: &str, ext: &str) -> String {
    let mut out = String::with_capacity(pattern.len() + 32);
    let mut rest = pattern;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let token = &after[..close];
        match token {
            "book" => out.push_str(book),
            "page" => out.push_str(page),
            "index" => out.push_str(index),
            "ext" => out.push_str(ext),
            _ => {
                out.push('{');
                out.push_str(token);
                out.push('}');
            }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

/// Neutralises untrusted token text so it can never inject path separators,
/// traversal segments, NUL bytes, or drive prefixes into a filename template.
fn sanitize_token_value(raw: &str) -> String {
    let mut flat: String = raw
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c == '\0' || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    while flat.contains("..") {
        flat = flat.replace("..", "_");
    }
    if flat == "." {
        return "_".to_owned();
    }
    flat
}

/// Turns an expanded filename string into one platform-safe leaf component.
fn sanitize_leaf_filename(raw: &str) -> Result<String, ExportError> {
    if raw.contains('\0') {
        return Err(ExportError::InvalidTemplate(
            "filename contains a NUL byte".into(),
        ));
    }
    // Collapse any path separators and `..` sequences so templates can never
    // write outside the target directory.
    let mut flat: String = raw
        .chars()
        .map(|c| if c == '/' || c == '\\' { '_' } else { c })
        .collect();
    while flat.contains("..") {
        flat = flat.replace("..", "_");
    }
    // Avoid a Windows drive prefix `C:` on the leading component.
    if flat == "." {
        flat = "_".to_owned();
    } else if flat.as_bytes().get(1) == Some(&b':') && flat.as_bytes()[0].is_ascii_alphabetic() {
        flat.replace_range(1..2, "_");
    }
    let safe =
        sanitize_export_path(&flat).map_err(|err| ExportError::InvalidTemplate(err.to_string()))?;
    let leaf = safe.components().join("_");
    if leaf.is_empty() || leaf == "." || leaf == ".." {
        return Err(ExportError::InvalidTemplate(
            "template resolved to an empty filename".into(),
        ));
    }
    Ok(leaf)
}

fn ensure_extension(leaf: String, ext: &str) -> String {
    let suffix = format!(".{ext}");
    if leaf.to_ascii_lowercase().ends_with(&suffix) {
        return leaf;
    }
    let combined = format!("{leaf}{suffix}");
    sanitize_leaf_filename(&combined).unwrap_or_else(|_| format!("export{suffix}"))
}

fn split_leaf_extension(leaf: &str) -> (&str, &str) {
    match leaf.rfind('.') {
        Some(dot) if dot > 0 => (&leaf[..dot], &leaf[dot..]),
        _ => (leaf, ""),
    }
}

fn numbered_leaf(stem: &str, ext: &str, n: usize) -> String {
    let suffix = format!(" ({n}){ext}");
    let max_stem = 255usize.saturating_sub(suffix.len());
    let cut = &stem[..stem.floor_char_boundary(max_stem)];
    format!("{cut}{suffix}")
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::codecs::{jpeg::JpegDecoder, png::PngDecoder, webp::WebPDecoder};

    use super::*;

    fn test_image() -> Bgra8Image {
        // 8x6 image with distinct quadrants and semi-transparency so rotation,
        // flip, effects and alpha handling are all observable pixel-by-pixel.
        Bgra8Image::from_fn(8, 6, |x, y| {
            let b = u8::try_from(x * 30).unwrap();
            let g = u8::try_from(y * 40).unwrap();
            let r = if x < 4 { 200 } else { 40 };
            let a = if y == 0 && x == 0 { 128 } else { 255 };
            [b, g, r, a]
        })
    }

    fn decode_rgba(format: ExportFormat, bytes: &[u8]) -> (u32, u32, Vec<u8>) {
        let img = match format {
            ExportFormat::Png => {
                let dec = PngDecoder::new(Cursor::new(bytes)).unwrap();
                image::DynamicImage::from_decoder(dec).unwrap().into_rgba8()
            }
            ExportFormat::Jpeg { .. } => {
                let dec = JpegDecoder::new(Cursor::new(bytes)).unwrap();
                image::DynamicImage::from_decoder(dec).unwrap().into_rgba8()
            }
            ExportFormat::WebP { .. } => {
                let dec = WebPDecoder::new(Cursor::new(bytes)).unwrap();
                image::DynamicImage::from_decoder(dec).unwrap().into_rgba8()
            }
        };
        let (w, h) = img.dimensions();
        (w, h, img.into_raw())
    }

    fn bgra_from_rgba(width: u32, height: u32, mut rgba: Vec<u8>) -> Bgra8Image {
        for px in rgba.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        Bgra8Image::from_raw(width, height, rgba)
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let serial = TEMP_SERIAL.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "leafturn-export-test-{label}-{}-{serial}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn png_and_webp_round_trip_match_compositor_pixels_exactly() {
        let source = test_image();
        for format in [ExportFormat::Png, ExportFormat::webp_lossless()] {
            let options = ExportOptions {
                format,
                transform: ExportTransform {
                    rotation_degrees: 90.0,
                    flip_horizontal: true,
                    filter: Filter::Nearest,
                    ..ExportTransform::default()
                },
                ..ExportOptions::default()
            };
            let exported = export_bgra(&source, &options, None).unwrap();
            assert_eq!((exported.pixels.width(), exported.pixels.height()), (6, 8));
            let (w, h, rgba) = decode_rgba(format, &exported.bytes);
            assert_eq!((w, h), (6, 8));
            let decoded = bgra_from_rgba(w, h, rgba);
            assert_eq!(decoded, exported.pixels, "exact round-trip for {format:?}");
        }
    }

    #[test]
    fn jpeg_round_trip_flattens_alpha_and_preserves_dimensions_and_colors() {
        let source = Bgra8Image::filled(16, 12, [40, 120, 220, 255]);
        let options = ExportOptions {
            format: ExportFormat::jpeg(95),
            transform: ExportTransform {
                rotation_degrees: 270.0,
                background: [255, 255, 255, 255],
                ..ExportTransform::default()
            },
            ..ExportOptions::default()
        };
        let exported = export_bgra(&source, &options, None).unwrap();
        let (w, h, rgba) = decode_rgba(options.format, &exported.bytes);
        assert_eq!((w, h), (12, 16));
        let decoded = bgra_from_rgba(w, h, rgba);
        for y in 0..h {
            for x in 0..w {
                let got = decoded.pixel(x, y);
                let want = exported.pixels.pixel(x, y);
                for c in 0..3 {
                    assert!(
                        got[c].abs_diff(want[c]) <= 4,
                        "channel {c} at ({x},{y}): got {got:?}, want {want:?}"
                    );
                }
                assert_eq!(got[3], 255);
            }
        }
    }

    #[test]
    fn active_pixel_effect_and_exif_orientation_apply_before_encoding() {
        // 2x1 RGBA with EXIF 6 (90° CW -> 1x2) and an invert-RGB effect.
        let rgba = vec![10, 20, 30, 255, 200, 150, 100, 255];
        let invert = |img: &mut Bgra8Image| {
            for px in img.as_bytes_mut().as_chunks_mut::<4>().0 {
                px[0] = 255 - px[0];
                px[1] = 255 - px[1];
                px[2] = 255 - px[2];
            }
        };
        let exported =
            export_rgba(2, 1, rgba, 6, &ExportOptions::default(), Some(&invert)).unwrap();
        assert_eq!((exported.pixels.width(), exported.pixels.height()), (1, 2));
        // Original pixel (0,0) RGBA=(10,20,30) -> BGRA=(30,20,10) -> inverted=(225,235,245)
        assert_eq!(exported.pixels.pixel(0, 0), [225, 235, 245, 255]);
        assert_eq!(exported.pixels.pixel(0, 1), [155, 105, 55, 255]);
        let (w, h, decoded_rgba) = decode_rgba(ExportFormat::Png, &exported.bytes);
        assert_eq!(bgra_from_rgba(w, h, decoded_rgba), exported.pixels);
    }

    #[test]
    fn filename_templates_sanitize_traversal_separators_nuls_and_windows_reserved_names() {
        let template = ExportTemplate::new("{book}-{page}-{index}.{ext}");
        let dangerous = ExportNameContext {
            book: "../../etc/passwd",
            page: "dir\\sub/..:CON*?<>|",
            index: 7,
            format: ExportFormat::Png,
        };
        let rendered = template.render_filename(&dangerous).unwrap();
        assert!(!rendered.contains(['/', '\\', '\0', ':', '*', '?', '<', '>', '|']));
        assert!(!rendered.contains(".."));
        assert!(rendered.ends_with(".png"));

        let reserved = ExportTemplate::new("{page}.{ext}")
            .render_filename(&ExportNameContext {
                book: "book",
                page: "CON",
                index: 1,
                format: ExportFormat::Png,
            })
            .unwrap();
        assert_eq!(reserved, "_CON.png");

        let nul_template = ExportTemplate::new("bad\0name.{ext}");
        assert!(matches!(
            nul_template.render_filename(&dangerous),
            Err(ExportError::InvalidTemplate(_))
        ));

        let drive = ExportTemplate::new("C:evil.{ext}")
            .render_filename(&ExportNameContext {
                book: "b",
                page: "p",
                index: 1,
                format: ExportFormat::webp_lossless(),
            })
            .unwrap();
        assert_eq!(drive, "C_evil.webp");
    }

    #[test]
    fn atomic_export_respects_overwrite_policies_and_refuses_symlinks() {
        let dir = TempDir::new("overwrite");
        let source = test_image();
        let template = ExportTemplate::new("{book}_{index}.{ext}");
        let ctx = ExportNameContext {
            book: "vol1",
            page: "p1",
            index: 1,
            format: ExportFormat::Png,
        };

        // First write succeeds and round-trips from disk.
        let (first_path, first_img) = export_bgra_to_dir(
            &source,
            dir.path(),
            &template,
            &ctx,
            &ExportOptions::default(),
            None,
        )
        .unwrap();
        assert_eq!(first_path, dir.path().join("vol1_1.png"));
        assert_eq!(fs::read(&first_path).unwrap(), first_img.bytes);

        // FailIfExists refuses without modifying the existing file.
        let err = export_bgra_to_dir(
            &Bgra8Image::filled(2, 2, [1, 2, 3, 255]),
            dir.path(),
            &template,
            &ctx,
            &ExportOptions {
                overwrite: OverwritePolicy::FailIfExists,
                ..ExportOptions::default()
            },
            None,
        )
        .unwrap_err();
        assert!(matches!(err, ExportError::AlreadyExists(_)));
        assert_eq!(fs::read(&first_path).unwrap(), first_img.bytes);

        // AutoNumber chooses vol1_1 (1).png and preserves original.
        let (second_path, _) = export_bgra_to_dir(
            &Bgra8Image::filled(2, 2, [1, 2, 3, 255]),
            dir.path(),
            &template,
            &ctx,
            &ExportOptions {
                overwrite: OverwritePolicy::AutoNumber,
                ..ExportOptions::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(second_path, dir.path().join("vol1_1 (1).png"));
        assert_eq!(fs::read(&first_path).unwrap(), first_img.bytes);

        // Overwrite replaces atomically.
        let replacement = Bgra8Image::filled(3, 3, [9, 8, 7, 255]);
        let (third_path, third_img) = export_bgra_to_dir(
            &replacement,
            dir.path(),
            &template,
            &ctx,
            &ExportOptions {
                overwrite: OverwritePolicy::Overwrite,
                ..ExportOptions::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(third_path, first_path);
        assert_eq!(fs::read(&first_path).unwrap(), third_img.bytes);

        // No stray temp files remain in the directory.
        let leftover: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with(".lt-export-"))
            .collect();
        assert!(leftover.is_empty(), "leftover temp files: {leftover:?}");

        // Symlink destination is refused even with Overwrite.
        #[cfg(unix)]
        {
            let link = dir.path().join("link.png");
            std::os::unix::fs::symlink(&first_path, &link).unwrap();
            let err =
                write_file_atomic(dir.path(), "link.png", b"data", OverwritePolicy::Overwrite)
                    .unwrap_err();
            assert!(matches!(err, ExportError::UnsafeDestination(_)));
        }
    }

    #[test]
    fn invalid_inputs_return_typed_errors() {
        let empty = Bgra8Image::filled(0, 4, [0; 4]);
        assert!(matches!(
            export_bgra(&empty, &ExportOptions::default(), None),
            Err(ExportError::EmptyImage)
        ));
        let valid = Bgra8Image::filled(2, 2, [0; 4]);
        assert!(matches!(
            export_bgra(
                &valid,
                &ExportOptions {
                    transform: ExportTransform {
                        scale: 0.0,
                        ..ExportTransform::default()
                    },
                    ..ExportOptions::default()
                },
                None
            ),
            Err(ExportError::InvalidTransform(_))
        ));
        assert!(matches!(
            export_rgba(2, 2, vec![0; 4], 0, &ExportOptions::default(), None),
            Err(ExportError::InvalidTransform(_))
        ));
        assert!(matches!(
            export_rgba(0, 2, vec![], 0, &ExportOptions::default(), None),
            Err(ExportError::EmptyImage)
        ));
        assert!(matches!(
            export_bgra(
                &valid,
                &ExportOptions {
                    transform: ExportTransform {
                        rotation_degrees: f64::NAN,
                        ..ExportTransform::default()
                    },
                    ..ExportOptions::default()
                },
                None
            ),
            Err(ExportError::InvalidTransform(_))
        ));
    }

    #[test]
    fn template_edge_cases_and_error_formatting_are_covered() {
        let tpl = ExportTemplate::default();
        assert_eq!(tpl.pattern(), "{book}_{page}_{index}.{ext}");
        let ctx = ExportNameContext {
            book: ".",
            page: "{unknown}{unclosed",
            index: 2,
            format: ExportFormat::jpeg(80),
        };
        let unknown = ExportTemplate::new("{book}_{other}_{unclosed")
            .render_filename(&ctx)
            .unwrap();
        assert!(unknown.ends_with(".jpg"));
        assert!(unknown.contains("{other}"));

        // Alpha flattening onto default white matte when JPEG background alpha is 0.
        let semi = Bgra8Image::filled(4, 4, [0, 0, 200, 128]);
        let jpeg = encode_image(&semi, ExportFormat::jpeg(90), [0, 0, 0, 0]).unwrap();
        assert!(!jpeg.is_empty());
        assert!(matches!(
            encode_image(&Bgra8Image::filled(0, 1, [0; 4]), ExportFormat::Png, [0; 4]),
            Err(ExportError::EmptyImage)
        ));

        let errors: Vec<ExportError> = vec![
            ExportError::EmptyImage,
            ExportError::InvalidTransform("bad"),
            ExportError::ImageTooLarge {
                width: 200_000,
                height: 200_000,
                bytes: 160_000_000_000,
                limit: MAX_EXPORT_BYTES,
            },
            ExportError::Unsupported("lossy webp"),
            ExportError::InvalidTemplate("tpl".into()),
            ExportError::AlreadyExists(PathBuf::from("a.png")),
            ExportError::CollisionLimitExceeded(PathBuf::from("a.png")),
            ExportError::UnsafeDestination(PathBuf::from("a.png")),
            ExportError::Io(io::Error::other("disk")),
        ];
        for err in &errors {
            assert!(!err.to_string().is_empty());
        }
        assert!(std::error::Error::source(errors.last().unwrap()).is_some());
        assert!(std::error::Error::source(&errors[0]).is_none());

        // N1: Lossy WebP returns typed Unsupported until a lossy encoder exists.
        let lossy_err = encode_image(
            &semi,
            ExportFormat::WebP {
                lossless: false,
                quality: 80,
            },
            [0; 4],
        )
        .unwrap_err();
        assert!(matches!(lossy_err, ExportError::Unsupported(_)));

        // R5/R6: Huge export dimensions fail with ImageTooLarge before allocating.
        let big = Bgra8Image::filled(1000, 1000, [0; 4]);
        let too_large = render_export_pixels(
            &big,
            &ExportTransform {
                scale: 10.0,
                ..ExportTransform::default()
            },
            None,
            NonZeroUsize::MIN,
        )
        .unwrap_err();
        assert!(matches!(too_large, ExportError::ImageTooLarge { .. }));

        // R10: Direct exclusive-create fallback never clobbers existing files or symlinks.
        let dir = TempDir::new("exclusive-fallback");
        let fresh = dir.path().join("fresh.png");
        assert!(write_exclusive_direct(&fresh, b"first").unwrap());
        assert_eq!(fs::read(&fresh).unwrap(), b"first");
        assert!(!write_exclusive_direct(&fresh, b"second").unwrap());
        assert_eq!(fs::read(&fresh).unwrap(), b"first");
        #[cfg(unix)]
        {
            let link = dir.path().join("sym.png");
            std::os::unix::fs::symlink(&fresh, &link).unwrap();
            assert!(!write_exclusive_direct(&link, b"clobber").unwrap());
            assert_eq!(fs::read(&fresh).unwrap(), b"first");
        }
    }
}
