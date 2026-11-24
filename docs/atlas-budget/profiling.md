# Profiling the cold 4K reveal (#103)

The method behind the attribution in [the atlas-budget README](README.md#the-cold-4k-reveal-103),
so the numbers can be repeated. Nothing here is built into the product except the
`raster_pixels` counter of each paint (`FrameReport`, and `max_raster_mpx` in the probe's
records).

## 1. What the main thread waits on

`lt-app` under `reader-session.sh` was started from a small parent that sampled
`/proc/<pid>/task/<pid>/syscall` and `wchan` every millisecond (the parent is needed: a
sibling cannot read `syscall` under `kernel.yama.ptrace_scope=1`), together with
`hwmon/*/freq1_input` and `gpu_busy_percent` of the Radeon. In the first 130 ms of a cold 4K open the
main thread is in `ioctl(renderD128, DRM_IOCTL_SYNCOBJ_TIMELINE_WAIT)`
(`drm_syncobj_array_wait_timeout`) for 49–53 ms after each of the first frames, while the GPU
reads 99–100% busy at 2200 MHz.

## 2. Time per call in GPUI's renderer

Applying this to `gpui-pre-wgpu` 0.3.12 `src/wgpu_renderer.rs` (a local `[patch.crates-io]`
path override; the crate is not ours) prints the time the main thread spends in
`get_current_texture` (`acquire`), in `render_frame` (`render_cpu`), waiting for the frame's own
submission with `LT_WG_SYNC` set (`gpu_wait`) and presenting. With `LT_TRACE_COLD` set it
writes one `WG` line per frame to stderr:

```diff
--- a/src/wgpu_renderer.rs
+++ b/src/wgpu_renderer.rs
@@ -1189,6 +1189,7 @@
             self.failed_frame_count = 0;
         }

+        let wg_t0 = std::time::Instant::now();
         let frame = match surface.get_current_texture() {
             wgpu::CurrentSurfaceTexture::Success(frame) => frame,
             wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
@@ -1210,6 +1211,7 @@
             }
         };

+        let wg_acquire = wg_t0.elapsed();
         // The acquired texture is the authority on frame dimensions; the surface
         // configuration is only a request.
         let size = Size {
@@ -1221,18 +1223,45 @@
             .create_view(&wgpu::TextureViewDescriptor::default());
         let premultiplied_alpha =
             self.surface_config.alpha_mode == wgpu::CompositeAlphaMode::PreMultiplied;
-        if let Err(error) = core.render_frame(
+        let wg_r0 = std::time::Instant::now();
+        let wg_idx = match core.render_frame(
             scene,
             &frame_view,
             size,
             premultiplied_alpha,
             wgpu::Color::TRANSPARENT,
         ) {
-            log::error!("{error:#}");
-            return false;
-        }
-
+            Ok(idx) => idx,
+            Err(error) => {
+                log::error!("{error:#}");
+                return false;
+            }
+        };
+        let wg_render = wg_r0.elapsed();
+        let wg_p0 = std::time::Instant::now();
+        let wg_wait = if std::env::var_os("LT_WG_SYNC").is_some() {
+            let _ = core.resources.device.poll(wgpu::PollType::Wait {
+                submission_index: Some(wg_idx),
+                timeout: None,
+            });
+            wg_p0.elapsed()
+        } else {
+            std::time::Duration::ZERO
+        };
+        let wg_q0 = std::time::Instant::now();
         core.resources.queue.present(frame);
+        if std::env::var_os("LT_TRACE_COLD").is_some() {
+            eprintln!(
+                "WG {:?} size={}x{} acquire={:.2} render_cpu={:.2} gpu_wait={:.2} present={:.2}",
+                wg_t0,
+                size.width.0,
+                size.height.0,
+                wg_acquire.as_secs_f64() * 1e3,
+                wg_render.as_secs_f64() * 1e3,
+                wg_wait.as_secs_f64() * 1e3,
+                wg_q0.elapsed().as_secs_f64() * 1e3,
+            );
+        }
         true
     }
 }
```

Before the change a cold 4K frame spent 49–53 ms in `acquire` (it waits for the previous
frame's GPU work); with `LT_WG_SYNC` the frame's own `gpu_wait` is 56 ms at first and falls by
about 2.2 ms a frame to 5 ms.

## 3. GPU time against the area the draws cover

For each frame of the first run in section 2 (one 4K window, Radeon 610M, before the change),
`bounds_mpx` is the sum of the draws' sprite bounds, the area GPUI rasterises because it clips in
the fragment shader. The least-squares line through the 25 frames is `gpu_wait = 5.0 ms +
0.0299 ms/Mpx x bounds_mpx`, r = 0.9998 (33 Gpx/s).

```csv
missing,upload_mib,bounds_mpx,gpu_wait_ms
96,1,1713.26,56.26
92,4,1642.15,53.91
88,4,1571.04,52.61
84,4,1499.94,50.00
80,4,1428.83,47.86
76,4,1357.72,45.47
72,4,1286.62,43.28
68,4,1215.51,41.26
64,4,1144.40,39.49
60,4,1073.29,36.97
56,4,1002.19,35.01
52,4,931.08,33.01
48,4,859.97,30.70
44,4,788.87,28.43
40,4,717.76,26.27
36,4,646.65,24.21
32,4,575.55,21.97
28,4,504.44,19.70
24,4,433.33,17.71
20,4,362.23,15.67
16,4,291.12,13.22
12,4,220.01,12.14
4,8,77.80,7.67
0,4,6.69,5.07
0,0,6.69,6.10
```

## 4. Upload and driver copy on their own

`upload-bench` has no window, so no compositor and no swapchain. It writes the 96 sprites of
the cold fit view into 24 fresh 1024 x 1024 textures with `queue.write_texture`, as GPUI's
atlas does, and waits for the GPU. `cargo run --release --offline -- 0x1002` (Radeon) or
`-- 0x10de` (NVIDIA):

| Adapter | 96 sprites, 1 or 4 a frame | 96 sprites in one frame | One 3328 x 2176 texture |
| --- | --- | --- | --- |
| Radeon 610M (RADV) | 17.0–19.3 ms | 42.8–44.1 ms | 4.4–4.9 ms |
| RTX 5090 | 6.9–9.7 ms | 10.8–11.3 ms | 3.2–3.7 ms |

```toml
[package]
name = "upload-bench"
version = "0.0.0"
edition = "2024"

[dependencies]
wgpu = { version = "=30.0.1", default-features = false, features = ["vulkan", "wgsl"] }
pollster = "0.4.0"

[workspace]
```

```rust
//! Writes 96 sprites of 512 x 512 BGRA into 24 fresh 1024 x 1024 textures the way GPUI's
//! atlas does (`queue.write_texture`, `MemoryHints::MemoryUsage`), with no window and no
//! compositor. Usage: upload-bench VENDOR_ID (0x1002 AMD, 0x10de NVIDIA).
use std::time::Instant;

fn main() {
    let vendor = std::env::args().nth(1).map_or(0x1002, |text| {
        u32::from_str_radix(text.trim_start_matches("0x"), 16).expect("a hex vendor id")
    });
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN))
        .into_iter()
        .find(|adapter| adapter.get_info().vendor == vendor)
        .expect("no such adapter");
    println!("{}", adapter.get_info().name);
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
        memory_hints: wgpu::MemoryHints::MemoryUsage,
        ..Default::default()
    }))
    .expect("device");

    let texture = |width, height| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        })
    };
    let write = |texture: &wgpu::Texture, x, y, width, height, data: &[u8]| {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: None,
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
    };
    let finish = || {
        queue.submit(std::iter::empty());
        device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .expect("poll");
    };
    let sprite = vec![0x7f_u8; 512 * 512 * 4];

    let warm = texture(1024, 1024);
    write(&warm, 0, 0, 512, 512, &sprite);
    finish();
    for round in 0..3 {
        for batch in [1, 4, 96] {
            let started = Instant::now();
            let pages: Vec<_> = (0..24).map(|_| texture(1024, 1024)).collect();
            for first in (0..96).step_by(batch) {
                for k in first..(first + batch).min(96) {
                    let (x, y) = ((k % 2) as u32 * 512, (k / 2 % 2) as u32 * 512);
                    write(&pages[k / 4], x, y, 512, 512, &sprite);
                }
                finish();
            }
            let ms = started.elapsed().as_secs_f64() * 1e3;
            println!("round {round}: 96 sprites, {batch:2} a frame: {ms:6.1} ms");
        }
        let (width, height) = (3328, 2176);
        let big = vec![0x55_u8; width as usize * height as usize * 4];
        let started = Instant::now();
        let fit = texture(width, height);
        write(&fit, 0, 0, width, height, &big);
        finish();
        println!(
            "round {round}: one {width} x {height} texture: {:6.1} ms",
            started.elapsed().as_secs_f64() * 1e3
        );
    }
}
```
