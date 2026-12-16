//! Light grid texture uploads (lightgrid.rs) made ready where the bytes
//! are: the grid job writes its skylight and local channels straight into
//! one mapped staging buffer in the textures' row layout, so taking a
//! finished grid on the main thread only records copies into the next
//! frame's encoder (`Renderer::upload_lightgrid`). A `queue.write_texture`
//! of the whole grid (8 MB skylight + 17 MB local) on the main thread
//! allocated a staging buffer and copied it there: up to 17 ms a build.
//! Every write of the two textures goes through here, so copies land in
//! the order they were made.

use egui_wgpu::wgpu;

use crate::lightgrid::dims;

/// Which grid texture a region goes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridTexture {
    /// Skylight and sun, two bytes a voxel (`LightGrid::data`).
    Sky,
    /// Filtered local radiance, four bytes a voxel (`LightGrid::local`).
    Local,
}

impl GridTexture {
    fn texel_bytes(self) -> usize {
        match self {
            GridTexture::Sky => 2,
            GridTexture::Local => 4,
        }
    }
}

/// Voxels `lo..=hi` (grid X, Y, Z) of one texture. `src` is the whole
/// grid's bytes (X fastest, then Z, then Y) or, `packed`, the box's own
/// bytes in the same order (`LocalPatch::data`).
pub struct GridRegion<'a> {
    pub texture: GridTexture,
    pub lo: [usize; 3],
    pub hi: [usize; 3],
    pub src: &'a [u8],
    pub packed: bool,
}

struct RegionCopy {
    texture: GridTexture,
    offset: u64,
    bytes_per_row: u32,
    lo: [usize; 3],
    hi: [usize; 3],
}

enum UploadData {
    Empty,
    /// Tightly packed CPU bytes uploaded via `queue.write_texture` on the
    /// render/main thread (`wasm32` so `BrowserWebGpu` never leaks transient
    /// `MAP_WRITE` `GPUBuffer`s, and OpenGL so worker threads never contend on
    /// `wgpu-hal`'s single `AdapterContext` lock).
    Bytes(Vec<u8>),
    /// Staging buffer mapped and filled directly on the worker thread (native
    /// Vulkan / DX12 / Metal).
    #[cfg(not(target_arch = "wasm32"))]
    Buffer(wgpu::Buffer),
}

/// Regions written into a staging buffer (native Vulkan/DX12/Metal) or packed
/// CPU bytes (`wasm32` and native OpenGL, uploaded via `queue.write_texture`
/// on the main thread).
pub struct GridUpload {
    data: UploadData,
    copies: Vec<RegionCopy>,
}

impl GridUpload {
    /// Lays `regions` out in one mapped buffer (rows padded to wgpu's copy
    /// alignment) on native multi-context backends, or tightly packed CPU
    /// bytes on `wasm32` and OpenGL (`Backend::Gl`). Regions outside the grid
    /// or whose bytes don't match their box are left out.
    pub fn new(device: &wgpu::Device, regions: &[GridRegion<'_>]) -> GridUpload {
        let staging = (!cfg!(target_arch = "wasm32") && !crate::gpu_caps::single_context_backend(device)).then_some(device);
        Self::from_regions(staging, regions)
    }

    /// Packs `regions` into CPU bytes without touching `wgpu::Device`.
    /// Intended for worker threads on single-context backends (OpenGL) so no
    /// `wgpu` handle even crosses to the worker thread.
    pub fn new_bytes(regions: &[GridRegion<'_>]) -> GridUpload {
        Self::from_regions(None, regions)
    }

    fn from_regions(device: Option<&wgpu::Device>, regions: &[GridRegion<'_>]) -> GridUpload {
        #[cfg(target_arch = "wasm32")]
        let device: Option<&wgpu::Device> = {
            let _ = device;
            None
        };
        let use_buffer = device.is_some();
        let [nx, ny, nz] = dims();
        let mut copies = Vec::with_capacity(regions.len());
        let mut used = Vec::with_capacity(regions.len());
        let mut size = 0u64;
        for r in regions {
            let bpp = r.texture.texel_bytes();
            if (0..3).any(|k| r.lo[k] > r.hi[k] || r.hi[k] >= [nx, ny, nz][k]) {
                continue;
            }
            let [w, d, h] = [0, 1, 2].map(|k| r.hi[k] - r.lo[k] + 1);
            let want = if r.packed { w * h * d * bpp } else { nx * ny * nz * bpp };
            if r.src.len() != want {
                continue;
            }
            let row = w * bpp;
            let bytes_per_row = if use_buffer {
                row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize)
            } else {
                row
            };
            copies.push(RegionCopy { texture: r.texture, offset: size, bytes_per_row: bytes_per_row as u32, lo: r.lo, hi: r.hi });
            used.push(r);
            size += (bytes_per_row * h * d) as u64;
        }
        if copies.is_empty() {
            return GridUpload { data: UploadData::Empty, copies };
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(device) = device {
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("light grid upload"),
                size,
                usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::MAP_WRITE,
                mapped_at_creation: true,
            });
            {
                let Ok(mut view) = buffer.get_mapped_range_mut(..) else {
                    return GridUpload { data: UploadData::Empty, copies: Vec::new() };
                };
                for (c, r) in copies.iter().zip(used) {
                    let bpp = r.texture.texel_bytes();
                    let [w, d, h] = [0, 1, 2].map(|k| r.hi[k] - r.lo[k] + 1);
                    let row = w * bpp;
                    let bpr = c.bytes_per_row as usize;
                    let at = c.offset as usize;
                    if !r.packed && w == nx && h == nz && bpr == row {
                        // (whole layers: one run of the grid's bytes)
                        let from = r.lo[1] * nz * nx * bpp;
                        view.slice(at..at + d * h * row).copy_from_slice(&r.src[from..from + d * h * row]);
                        continue;
                    }
                    for y in 0..d {
                        for z in 0..h {
                            let dst = at + (y * h + z) * bpr;
                            let src = if r.packed {
                                (y * h + z) * row
                            } else {
                                (((r.lo[1] + y) * nz + r.lo[2] + z) * nx + r.lo[0]) * bpp
                            };
                            view.slice(dst..dst + row).copy_from_slice(&r.src[src..src + row]);
                        }
                    }
                }
            }
            buffer.unmap();
            return GridUpload { data: UploadData::Buffer(buffer), copies };
        }
        let mut bytes = vec![0u8; size as usize];
        for (c, r) in copies.iter().zip(used) {
            let bpp = r.texture.texel_bytes();
            let [w, d, h] = [0, 1, 2].map(|k| r.hi[k] - r.lo[k] + 1);
            let row = w * bpp;
            let bpr = c.bytes_per_row as usize;
            let at = c.offset as usize;
            if r.packed {
                bytes[at..at + d * h * row].copy_from_slice(r.src);
                continue;
            }
            if w == nx && h == nz && bpr == row {
                let from = r.lo[1] * nz * nx * bpp;
                bytes[at..at + d * h * row].copy_from_slice(&r.src[from..from + d * h * row]);
                continue;
            }
            for y in 0..d {
                for z in 0..h {
                    let dst = at + (y * h + z) * bpr;
                    let src = (((r.lo[1] + y) * nz + r.lo[2] + z) * nx + r.lo[0]) * bpp;
                    bytes[dst..dst + row].copy_from_slice(&r.src[src..src + row]);
                }
            }
        }
        GridUpload { data: UploadData::Bytes(bytes), copies }
    }

    /// A build's upload (lightgrid::build_grid): from scratch, both whole
    /// channels; built on the last one, the skylight's changed box and the
    /// local patches. The bytes the GPU then has are let go from `build`.
    pub fn of_build(device: &wgpu::Device, build: &mut crate::lightgrid::GridBuild) -> GridUpload {
        Self::of_build_for(Some(device), build)
    }

    /// Like [`of_build`], passing `None` on single-context backends (OpenGL)
    /// to pack CPU bytes without touching `wgpu::Device`.
    pub fn of_build_for(device: Option<&wgpu::Device>, build: &mut crate::lightgrid::GridBuild) -> GridUpload {
        let [nx, ny, nz] = dims();
        let full = ([0; 3], [nx - 1, ny - 1, nz - 1]);
        let mut regions = Vec::with_capacity(2 + build.patches.len());
        let sky = if build.incremental { build.changed } else { Some(full) };
        if let Some((lo, hi)) = sky {
            regions.push(GridRegion { texture: GridTexture::Sky, lo, hi, src: &build.grid.data, packed: false });
        }
        if !build.incremental {
            regions.push(GridRegion { texture: GridTexture::Local, lo: full.0, hi: full.1, src: &build.grid.local, packed: false });
        }
        regions.extend(build.patches.iter().map(|p| GridRegion { texture: GridTexture::Local, lo: p.lo, hi: p.hi, src: &p.data, packed: true }));
        let up = match device {
            Some(d) => GridUpload::new(d, &regions),
            None => GridUpload::new_bytes(&regions),
        };
        build.grid.local = Vec::new();
        build.patches = Vec::new();
        up
    }

    /// Re-lit boxes of the local channel (LocalLights::update).
    pub fn of_patches(device: &wgpu::Device, patches: &[crate::lightgrid::LocalPatch]) -> GridUpload {
        Self::of_patches_for(Some(device), patches)
    }

    /// Like [`of_patches`], passing `None` on single-context backends (OpenGL)
    /// to pack CPU bytes without touching `wgpu::Device`.
    pub fn of_patches_for(device: Option<&wgpu::Device>, patches: &[crate::lightgrid::LocalPatch]) -> GridUpload {
        let regions: Vec<_> = patches.iter().map(|p| GridRegion { texture: GridTexture::Local, lo: p.lo, hi: p.hi, src: &p.data, packed: true }).collect();
        match device {
            Some(d) => GridUpload::new(d, &regions),
            None => GridUpload::new_bytes(&regions),
        }
    }

    pub fn is_empty(&self) -> bool {
        matches!(self.data, UploadData::Empty) || self.copies.is_empty()
    }

    /// True when the upload carries CPU-packed bytes (`queue.write_texture`)
    /// rather than a mapped `wgpu::Buffer` (used on `wasm32` and OpenGL).
    pub fn uses_cpu_bytes(&self) -> bool {
        matches!(self.data, UploadData::Bytes(_))
    }

    /// Records the copies into `encoder` (staging buffer) or writes straight
    /// to `queue` (CPU bytes, ordered before the frame's `queue.submit`).
    /// The texture is X, Z, Y: rows of X along Z, layers along Y.
    pub(crate) fn encode(
        &self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        sky: &wgpu::Texture,
        local: &wgpu::Texture,
    ) {
        match &self.data {
            UploadData::Empty => {}
            UploadData::Bytes(bytes) => {
                let _ = encoder;
                for c in &self.copies {
                    let [w, d, h] = [0, 1, 2].map(|k| (c.hi[k] - c.lo[k] + 1) as u32);
                    let byte_len = c.bytes_per_row as usize * h as usize * d as usize;
                    let start = c.offset as usize;
                    let Some(slice) = bytes.get(start..start + byte_len) else { continue };
                    queue.write_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: if c.texture == GridTexture::Sky { sky } else { local },
                            mip_level: 0,
                            origin: wgpu::Origin3d { x: c.lo[0] as u32, y: c.lo[2] as u32, z: c.lo[1] as u32 },
                            aspect: wgpu::TextureAspect::All,
                        },
                        slice,
                        wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(c.bytes_per_row),
                            rows_per_image: Some(h),
                        },
                        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: d },
                    );
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            UploadData::Buffer(buffer) => {
                let _ = queue;
                for c in &self.copies {
                    let [w, d, h] = [0, 1, 2].map(|k| (c.hi[k] - c.lo[k] + 1) as u32);
                    encoder.copy_buffer_to_texture(
                        wgpu::TexelCopyBufferInfo {
                            buffer,
                            layout: wgpu::TexelCopyBufferLayout { offset: c.offset, bytes_per_row: Some(c.bytes_per_row), rows_per_image: Some(h) },
                        },
                        wgpu::TexelCopyTextureInfo {
                            texture: if c.texture == GridTexture::Sky { sky } else { local },
                            mip_level: 0,
                            origin: wgpu::Origin3d { x: c.lo[0] as u32, y: c.lo[2] as u32, z: c.lo[1] as u32 },
                            aspect: wgpu::TextureAspect::All,
                        },
                        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: d },
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_bytes_packs_sky_and_local_patches() {
        let [nx, ny, nz] = dims();
        let sky = vec![0xABu8; nx * ny * nz * 2];
        let patch = vec![0x5Au8; 2 * 3 * 4 * 4];
        let up = GridUpload::new_bytes(&[
            GridRegion { texture: GridTexture::Sky, lo: [0, 0, 0], hi: [nx - 1, 1, nz - 1], src: &sky, packed: false },
            GridRegion { texture: GridTexture::Local, lo: [1, 2, 3], hi: [2, 4, 6], src: &patch, packed: true },
        ]);
        assert!(!up.is_empty());
        assert!(up.uses_cpu_bytes());
        assert_eq!(up.copies.len(), 2);
        match &up.data {
            UploadData::Bytes(bytes) => {
                let sky_len = nx * nz * 2 * 2;
                assert_eq!(bytes.len(), sky_len + patch.len());
                assert!(bytes[..sky_len].iter().all(|&b| b == 0xAB));
                assert!(bytes[sky_len..].iter().all(|&b| b == 0x5A));
            }
            _ => panic!("expected CPU bytes"),
        }
    }
}
