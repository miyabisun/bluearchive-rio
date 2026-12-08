//! Direct3D 11 compute engine for GPU-resident capture frames:
//! - Static-frame diff skip (`diff_cs`, < 0.2 ms at 2370x1333 with 4-byte readback)
//! - Batched Triangle-filtered face ROI extraction (`extract_patches_cs`)
//! - Batched L1 distance matrix against pre-uploaded student face templates (`match_faces_cs`)
//! - Small ROI CPU readback and on-demand full-frame readback for MCP screenshots.

use std::{
    ffi::c_void,
    mem::size_of,
    ptr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use image::RgbImage;
use windows::{
    Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile},
            Direct3D::{
                D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0,
                D3D_FEATURE_LEVEL_11_1, D3D_SRV_DIMENSION_BUFFER, ID3DBlob,
            },
            Direct3D11::{
                D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE,
                D3D11_BIND_UNORDERED_ACCESS, D3D11_BOX, D3D11_BUFFER_DESC, D3D11_BUFFER_UAV,
                D3D11_CPU_ACCESS_READ, D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ, D3D11_MAP_WRITE_DISCARD,
                D3D11_MAPPED_SUBRESOURCE, D3D11_RESOURCE_MISC_BUFFER_STRUCTURED, D3D11_SDK_VERSION,
                D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
                D3D11_UAV_DIMENSION_BUFFER, D3D11_UNORDERED_ACCESS_VIEW_DESC, D3D11_USAGE_DEFAULT,
                D3D11_USAGE_DYNAMIC, D3D11_USAGE_IMMUTABLE, D3D11_USAGE_STAGING, D3D11CreateDevice,
                ID3D11Buffer, ID3D11ComputeShader, ID3D11Device, ID3D11DeviceContext,
                ID3D11Multithread, ID3D11Resource, ID3D11ShaderResourceView, ID3D11Texture2D,
                ID3D11UnorderedAccessView,
            },
            Dxgi::{
                Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC},
                DXGI_ERROR_WAS_STILL_DRAWING, IDXGIDevice, IDXGIDevice3,
            },
        },
    },
    core::{Interface, PCSTR, Param},
};

use crate::{
    Squad,
    history::{
        Anchor, Area, FACE_FAR, FACE_NEAR, FACE_ROI_PIXELS, FACE_ROI_W, FACE_Y0, FACE_Y1, FARTHER,
        FaceQuery, NEAR_BY, Places, SquadBank, clear, scale as screen_scale, spot, spot_at,
    },
};

const DIFF_HLSL: &str = r#"
Texture2D<unorm float4> currTex : register(t0);
Texture2D<unorm float4> prevTex : register(t1);
RWStructuredBuffer<uint> diffOut : register(u0);

cbuffer DiffParams : register(b0) {
    uint4 rects[4];
    uint rect_count;
    uint pad0;
    uint pad1;
    uint pad2;
};

groupshared uint s_diff;

[numthreads(16, 16, 1)]
void main(uint3 dtid : SV_DispatchThreadID, uint gidx : SV_GroupIndex) {
    if (gidx == 0) {
        s_diff = 0;
    }
    GroupMemoryBarrierWithGroupSync();

    if (dtid.z < rect_count) {
        uint4 r = rects[dtid.z];
        if (dtid.x < r.z && dtid.y < r.w) {
            int3 pos = int3(int(r.x + dtid.x), int(r.y + dtid.y), 0);
            float3 c = currTex.Load(pos).rgb;
            float3 p = prevTex.Load(pos).rgb;
            uint3 cu = uint3(round(c * 255.0));
            uint3 pu = uint3(round(p * 255.0));
            if (any(cu != pu)) {
                InterlockedOr(s_diff, 1u);
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();

    if (gidx == 0 && s_diff != 0u) {
        InterlockedOr(diffOut[0], 1u);
    }
}
"#;

const EXTRACT_HLSL: &str = r#"
struct PatchJob {
    uint x0;
    uint y0;
    uint sw;
    uint sh;
    uint r0;
    uint r1;
    uint out_base;
    uint pad;
};

Texture2D<unorm float4> frameTex : register(t0);
StructuredBuffer<PatchJob> jobs : register(t1);
RWStructuredBuffer<uint> patchesOut : register(u0);

[numthreads(15, 18, 1)]
void main(uint3 gtid : SV_GroupThreadID, uint3 gid : SV_GroupID) {
    PatchJob job = jobs[gid.x];
    uint rx = gtid.x;
    uint ry = gtid.y;
    uint out_x = 4u + rx;
    uint out_y = 3u + ry;

    if (out_y < job.r0 || out_y >= job.r1) {
        patchesOut[job.out_base + ry * 15u + rx] = 0u;
        return;
    }

    float ratio_x = float(job.sw) / 24.0;
    float sratio_x = max(ratio_x, 1.0);
    float cx = (float(out_x) + 0.5) * ratio_x;
    int lx = clamp(int(floor(cx - sratio_x)), 0, int(job.sw) - 1);
    int rx_end = clamp(int(ceil(cx + sratio_x)), lx + 1, int(job.sw));
    cx -= 0.5;

    float ratio_y = float(job.sh) / 24.0;
    float sratio_y = max(ratio_y, 1.0);
    float cy = (float(out_y) + 0.5) * ratio_y;
    int ly = clamp(int(floor(cy - sratio_y)), 0, int(job.sh) - 1);
    int ry_end = clamp(int(ceil(cy + sratio_y)), ly + 1, int(job.sh));
    cy -= 0.5;

    float3 sum_rgb = float3(0.0, 0.0, 0.0);
    float sum_wy = 0.0;
    for (int iy = ly; iy < ry_end; ++iy) {
        float wy = max(1.0 - abs((float(iy) - cy) / sratio_y), 0.0);
        if (wy <= 0.0) {
            continue;
        }
        float3 row_rgb = float3(0.0, 0.0, 0.0);
        float sum_wx = 0.0;
        for (int ix = lx; ix < rx_end; ++ix) {
            float wx = max(1.0 - abs((float(ix) - cx) / sratio_x), 0.0);
            if (wx <= 0.0) {
                continue;
            }
            float3 px = frameTex.Load(int3(int(job.x0) + ix, int(job.y0) + iy, 0)).rgb;
            row_rgb += px * wx;
            sum_wx += wx;
        }
        sum_rgb += (row_rgb / max(sum_wx, 1e-6)) * wy;
        sum_wy += wy;
    }

    float3 scaled = clamp(round((sum_rgb / max(sum_wy, 1e-6)) * 255.0), 0.0, 255.0);
    uint r = uint(scaled.r);
    uint g = uint(scaled.g);
    uint b = uint(scaled.b);
    patchesOut[job.out_base + ry * 15u + rx] = r | (g << 8u) | (b << 16u);
}
"#;

const MATCH_HLSL: &str = r#"
struct MatchJob {
    uint patch_start;
    uint patch_count;
    uint tmpl_offset;
    uint tmpl_count;
    uint p_start;
    uint p_end;
    uint out_offset;
    uint use_cand_list;
};

StructuredBuffer<uint> patches : register(t0);
StructuredBuffer<uint> templates : register(t1);
StructuredBuffer<MatchJob> jobs : register(t2);
StructuredBuffer<uint> candIndices : register(t3);
RWStructuredBuffer<uint> sumsOut : register(u0);

groupshared uint s_patch[270];

[numthreads(64, 1, 1)]
void main(uint3 gtid : SV_GroupThreadID, uint3 gid : SV_GroupID) {
    MatchJob job = jobs[gid.y];
    uint sid = gid.x * 64u + gtid.x;
    bool active = sid < job.tmpl_count;
    uint t_base = 0u;
    if (active) {
        uint s_idx = (job.use_cand_list != 0u)
            ? candIndices[job.tmpl_offset + sid]
            : (job.tmpl_offset + sid);
        t_base = s_idx * 270u;
    }

    uint best = 0xFFFFFFFFu;
    uint p_start = job.p_start;
    uint p_end = job.p_end;

    for (uint k = 0u; k < job.patch_count; ++k) {
        uint p_base = (job.patch_start + k) * 270u;
        for (uint p = p_start + gtid.x; p < p_end; p += 64u) {
            s_patch[p] = patches[p_base + p];
        }
        GroupMemoryBarrierWithGroupSync();

        if (active) {
            uint sum = 0u;
            for (uint p = p_start; p < p_end; ++p) {
                uint t = templates[t_base + p];
                uint mask = (t >> 24u) & 1u;
                uint s = s_patch[p];
                int dr = int(s & 0xFFu) - int(t & 0xFFu);
                int dg = int((s >> 8u) & 0xFFu) - int((t >> 8u) & 0xFFu);
                int db = int((s >> 16u) & 0xFFu) - int((t >> 16u) & 0xFFu);
                sum += uint(abs(dr) + abs(dg) + abs(db)) * mask;
            }
            best = min(best, sum);
        }
        GroupMemoryBarrierWithGroupSync();
    }

    if (active) {
        sumsOut[job.out_offset + sid] = best;
    }
}
"#;

/// Maximum number of pixel rectangles compared in a single `diff_cs` dispatch.
const MAX_DIFF_RECTS: usize = 4;

/// Maximum time to yield between `D3D11_MAP_FLAG_DO_NOT_WAIT` polls before backing off
/// to a short sleep, avoiding OS timer-tick stalls on sub-millisecond GPU readbacks
/// while keeping `ID3D11Multithread` unlocked for concurrent WGC frame copies.
const MAP_YIELD_BUDGET: Duration = Duration::from_millis(2);
/// Maximum time to poll with `D3D11_MAP_FLAG_DO_NOT_WAIT` before issuing one blocking
/// `Map(D3D11_MAP_READ, 0)` fallback to surface device-removed or hung-GPU errors.
const MAP_POLL_TIMEOUT: Duration = Duration::from_millis(200);

#[repr(C)]
#[derive(Clone, Copy)]
struct DiffParams {
    rects: [[u32; 4]; MAX_DIFF_RECTS],
    rect_count: u32,
    pad0: u32,
    pad1: u32,
    pad2: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PatchJob {
    x0: u32,
    y0: u32,
    sw: u32,
    sh: u32,
    r0: u32,
    r1: u32,
    out_base: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MatchJob {
    patch_start: u32,
    patch_count: u32,
    tmpl_offset: u32,
    tmpl_count: u32,
    p_start: u32,
    p_end: u32,
    out_offset: u32,
    use_cand_list: u32,
}

/// Enables D3D11 multithread protection on an immediate device context so concurrent
/// calls from `windows-capture`, the watch thread, and MCP readbacks serialize safely.
pub(crate) fn enable_multithread_protection(context: &ID3D11DeviceContext) {
    if let Ok(multithread) = context.cast::<ID3D11Multithread>() {
        // SAFETY: `multithread` is a valid COM interface queried from `context`.
        // The return value is the previous protection state, which we do not need.
        unsafe {
            let _ = multithread.SetMultithreadProtected(true);
        }
    }
}

/// Queries the human-readable DXGI adapter description for `device`.
pub(crate) fn adapter_name(device: &ID3D11Device) -> Option<String> {
    let dxgi: IDXGIDevice = device.cast().ok()?;
    // SAFETY: `dxgi` is a valid `IDXGIDevice` queried from `device`.
    let adapter = unsafe { dxgi.GetAdapter() }.ok()?;
    // SAFETY: `adapter` is a valid `IDXGIAdapter`.
    let desc = unsafe { adapter.GetDesc() }.ok()?;
    let end = desc
        .Description
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(desc.Description.len());
    let name = String::from_utf16_lossy(&desc.Description[..end])
        .trim()
        .to_owned();
    (!name.is_empty()).then_some(name)
}

/// Maps a D3D11 staging resource for CPU read without holding the `ID3D11Multithread`
/// critical section across the GPU fence wait.
///
/// # Safety
/// `resource` must be a valid D3D11 staging resource with `D3D11_CPU_ACCESS_READ`
/// belonging to `context`'s device.
unsafe fn map_read_staging<R>(
    context: &ID3D11DeviceContext,
    resource: &R,
    label: &str,
) -> Result<D3D11_MAPPED_SUBRESOURCE, String>
where
    for<'a> &'a R: Param<ID3D11Resource>,
{
    // Flush queued GPU work once so the GPU begins executing immediately and releases
    // the `ID3D11Multithread` lock before polling for completion.
    // SAFETY: caller guarantees `context` is valid.
    unsafe { context.Flush() };
    let start = Instant::now();
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    loop {
        // SAFETY: caller guarantees `resource` is a valid readable staging resource on `context`.
        let attempt = unsafe {
            context.Map(
                resource,
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&mut mapped),
            )
        };
        match attempt {
            Ok(()) => return Ok(mapped),
            Err(err) if err.code() == DXGI_ERROR_WAS_STILL_DRAWING => {
                let elapsed = start.elapsed();
                if elapsed >= MAP_POLL_TIMEOUT {
                    // SAFETY: fallback blocking map surfaces any terminal device-lost error.
                    unsafe {
                        context
                            .Map(resource, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                            .map_err(|e| format!("Map({label}) failed: {e}"))?;
                    }
                    return Ok(mapped);
                }
                if elapsed < MAP_YIELD_BUDGET {
                    std::thread::yield_now();
                } else {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            Err(err) => return Err(format!("Map({label}) failed: {err}")),
        }
    }
}

/// GPU-resident RGBA8 client-area texture and its shader resource view.
///
/// Writers acquire exclusive ownership (`&mut GpuTex`, via fresh creation or `Arc::try_unwrap`)
/// before issuing `CopySubresourceRegion` / `UpdateSubresource`. Once shared in an `Arc<GpuTex>`,
/// the texture is strictly read-only for watch-thread compute/ROI reads and MCP screenshots.
pub(crate) struct GpuTex {
    pub(crate) device: ID3D11Device,
    pub(crate) context: ID3D11DeviceContext,
    pub(crate) tex: ID3D11Texture2D,
    pub(crate) srv: ID3D11ShaderResourceView,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

// SAFETY: `ID3D11Device` is free-threaded, `ID3D11Multithread` protection is enabled on
// `context` before any `GpuTex` is shared across threads, and writes require `&mut GpuTex`.
unsafe impl Send for GpuTex {}
unsafe impl Sync for GpuTex {}

impl GpuTex {
    /// Allocates a new GPU-resident RGBA8 texture and SRV on `device`.
    pub(crate) fn new(
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        width: u32,
        height: u32,
    ) -> Result<Self, String> {
        let (tex, srv) = create_frame_tex(&device, width, height)?;
        Ok(Self {
            device,
            context,
            tex,
            srv,
            width,
            height,
        })
    }

    /// Returns whether this texture resides on `device` with dimensions `(width, height)`.
    pub(crate) fn same_device_and_size(
        &self,
        device: &ID3D11Device,
        width: u32,
        height: u32,
    ) -> bool {
        &self.device == device && self.width == width && self.height == height
    }

    /// Copies the client sub-rectangle `(left, top, width, height)` of a live capture texture
    /// into this GPU texture asynchronously without stalling the caller on `Map(READ)`.
    pub(crate) fn copy_from(
        &mut self,
        src: &ID3D11Texture2D,
        (left, top, width, height): (u32, u32, u32, u32),
    ) {
        let src_box = D3D11_BOX {
            left,
            top,
            front: 0,
            right: left + width,
            bottom: top + height,
            back: 1,
        };
        // SAFETY: `self.tex` and `src` reside on the same D3D11 device, `&mut self` guarantees
        // exclusive write access, and `(left, top, width, height)` was bounds-checked by caller.
        unsafe {
            self.context
                .CopySubresourceRegion(&self.tex, 0, 0, 0, 0, src, 0, Some(&src_box));
        }
    }

    /// Flushes deferred D3D11 destructions and asks DXGI to trim driver-retained scratch pools.
    pub(crate) fn trim_device(&self) {
        trim_d3d11_device(&self.device, &self.context);
    }

    /// Reads back the entire GPU-resident texture as tightly packed RGB8 using a temporary
    /// staging texture that is released immediately after mapping.
    pub(crate) fn readback_full_rgb(&self) -> Result<RgbImage, String> {
        let staging = create_staging_tex(&self.device, self.width, self.height)?;
        let src_box = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: self.width,
            bottom: self.height,
            back: 1,
        };
        // SAFETY: `staging` is `width x height` RGBA8 with `D3D11_CPU_ACCESS_READ`.
        let rgb = unsafe {
            self.context
                .CopySubresourceRegion(&staging, 0, 0, 0, 0, &self.tex, 0, Some(&src_box));
            let mapped = map_read_staging(&self.context, &staging, "full rgb staging")?;
            let rgb = copy_rgba_to_rgb(
                mapped.pData.cast::<u8>(),
                mapped.RowPitch as usize,
                0,
                0,
                self.width as usize,
                self.height as usize,
            );
            self.context.Unmap(&staging, 0);
            rgb
        };
        drop(staging);
        // SAFETY: flushing allows D3D11 to reclaim the dropped staging texture immediately.
        unsafe { self.context.Flush() };
        RgbImage::from_raw(self.width, self.height, rgb)
            .ok_or_else(|| "full RGB buffer size mismatch".to_owned())
    }

    /// Reads back the entire GPU-resident texture as tightly packed RGBA8 using a temporary
    /// staging texture that is released immediately after mapping.
    pub(crate) fn readback_full_rgba(&self) -> Result<(u32, u32, Vec<u8>), String> {
        let staging = create_staging_tex(&self.device, self.width, self.height)?;
        let src_box = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: self.width,
            bottom: self.height,
            back: 1,
        };
        let row_bytes = self.width as usize * 4;
        let mut rgba = vec![0u8; row_bytes * self.height as usize];
        // SAFETY: `staging` is `width x height` RGBA8 with `D3D11_CPU_ACCESS_READ`.
        unsafe {
            self.context
                .CopySubresourceRegion(&staging, 0, 0, 0, 0, &self.tex, 0, Some(&src_box));
            let mapped = map_read_staging(&self.context, &staging, "full rgba staging")?;
            let pitch = mapped.RowPitch as usize;
            let base = mapped.pData.cast::<u8>();
            for y in 0..self.height as usize {
                ptr::copy_nonoverlapping(
                    base.add(y * pitch),
                    rgba.as_mut_ptr().add(y * row_bytes),
                    row_bytes,
                );
            }
            self.context.Unmap(&staging, 0);
        }
        drop(staging);
        // SAFETY: flushing allows D3D11 to reclaim the dropped staging texture immediately.
        unsafe { self.context.Flush() };
        Ok((self.width, self.height, rgba))
    }
}

fn trim_d3d11_device(device: &ID3D11Device, context: &ID3D11DeviceContext) {
    // SAFETY: immediate context and DXGI device belong to `device`.
    unsafe {
        context.Flush();
        if let Ok(dxgi) = device.cast::<IDXGIDevice3>() {
            dxgi.Trim();
        }
    }
}

/// Read-only view over a mapped D3D11 RGBA8 staging texture sub-rectangle.
pub(crate) struct MappedRgba<'a> {
    data: &'a [u8],
    pitch: usize,
    width: u32,
    height: u32,
}

impl<'a> MappedRgba<'a> {
    #[inline]
    pub(crate) fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub(crate) fn height(&self) -> u32 {
        self.height
    }

    /// Returns the RGBA8 bytes for row `y` (`width * 4` bytes).
    #[inline]
    pub(crate) fn row(&self, y: u32) -> &'a [u8] {
        let start = y as usize * self.pitch;
        &self.data[start..start + self.width as usize * 4]
    }

    /// Returns `[r, g, b]` at `(x, y)`.
    #[inline]
    pub(crate) fn rgb(&self, x: u32, y: u32) -> [u8; 3] {
        let off = y as usize * self.pitch + x as usize * 4;
        [self.data[off], self.data[off + 1], self.data[off + 2]]
    }

    /// Copies a small sub-rectangle `(rx, ry, w, h)` into a tightly packed `RgbImage`.
    pub(crate) fn crop_rgb(&self, (rx, ry, w, h): (u32, u32, u32, u32)) -> Option<RgbImage> {
        if w == 0 || h == 0 || rx + w > self.width || ry + h > self.height {
            return None;
        }
        let mut rgb = vec![0u8; (w as usize) * (h as usize) * 3];
        let dst_row_bytes = w as usize * 3;
        for y in 0..h as usize {
            let src_start = (ry as usize + y) * self.pitch + rx as usize * 4;
            let src_row = &self.data[src_start..src_start + w as usize * 4];
            let dst_row = &mut rgb[y * dst_row_bytes..(y + 1) * dst_row_bytes];
            for (dst, src) in dst_row
                .as_chunks_mut::<3>()
                .0
                .iter_mut()
                .zip(src_row.as_chunks::<4>().0)
            {
                dst[0] = src[0];
                dst[1] = src[1];
                dst[2] = src[2];
            }
        }
        RgbImage::from_raw(w, h, rgb)
    }
}

/// Panic-safe RAII guard that unmaps a D3D11 staging texture on drop.
struct StagingMapGuard<'a> {
    context: &'a ID3D11DeviceContext,
    staging: &'a ID3D11Texture2D,
}

impl Drop for StagingMapGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: `staging` was successfully mapped on `context` when this guard was created.
        unsafe {
            self.context.Unmap(self.staging, 0);
        }
    }
}

/// Unpacks RGBA8 pixels from a pitched D3D11 staging texture sub-rectangle into tightly
/// packed RGB8 bytes.
///
/// # Safety
/// `base` must be valid for reads up to `(dy + height - 1) * pitch + (dx + width) * 4` bytes.
unsafe fn copy_rgba_to_rgb(
    base: *const u8,
    pitch: usize,
    dx: usize,
    dy: usize,
    width: usize,
    height: usize,
) -> Vec<u8> {
    let mut rgb = vec![0u8; width * height * 3];
    let dst_row_bytes = width * 3;
    for y in 0..height {
        // SAFETY: guaranteed by caller's staging surface bounds contract.
        let src_row =
            unsafe { std::slice::from_raw_parts(base.add((dy + y) * pitch + dx * 4), width * 4) };
        let dst_row = &mut rgb[y * dst_row_bytes..(y + 1) * dst_row_bytes];
        for (dst, src) in dst_row
            .as_chunks_mut::<3>()
            .0
            .iter_mut()
            .zip(src_row.as_chunks::<4>().0)
        {
            dst[0] = src[0];
            dst[1] = src[1];
            dst[2] = src[2];
        }
    }
    rgb
}

struct StagingTex {
    width: u32,
    height: u32,
    tex: ID3D11Texture2D,
}

struct DynamicBuf {
    capacity: usize,
    stride: u32,
    buf: ID3D11Buffer,
    srv: ID3D11ShaderResourceView,
}

struct RwBuf {
    capacity: usize,
    stride: u32,
    buf: ID3D11Buffer,
    srv: ID3D11ShaderResourceView,
    uav: ID3D11UnorderedAccessView,
}

struct ReadbackBuf {
    capacity: usize,
    buf: ID3D11Buffer,
}

/// Minimum persistent ROI staging budget (`4 MiB`), covering active 60fps ROI batches at
/// `<= 2370x1333`.
const MIN_PERSISTENT_STAGING_BYTES: usize = 4 * 1024 * 1024;
/// Upper bound on persistent ROI staging budget (`16 MiB`), covering high-resolution
/// (`2560x1440`, `3072x1728`, `3840x2160`) list scroll bands (~4.3–9.6 MiB) and history
/// damage columns (~3.1–8.1 MiB) without per-frame reallocation while keeping full-screen
/// readbacks temporary.
const MAX_PERSISTENT_STAGING_BYTES: usize = 16 * 1024 * 1024;

/// Hardware Direct3D 11 compute engine for GPU-resident frame diffing, batched face
/// recognition, ROI readback, and on-demand full-frame screenshots.
pub struct GpuEngine {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    adapter_name: Option<String>,
    diff_cs: ID3D11ComputeShader,
    extract_cs: ID3D11ComputeShader,
    match_cs: ID3D11ComputeShader,
    diff_cb: ID3D11Buffer,
    diff_out: RwBuf,
    diff_staging: ReadbackBuf,
    _templates_buf: ID3D11Buffer,
    templates_srv: ID3D11ShaderResourceView,
    main_count: u32,
    support_offset: u32,
    patch_jobs_buf: Option<DynamicBuf>,
    patches_buf: Option<RwBuf>,
    match_jobs_buf: Option<DynamicBuf>,
    cand_indices_buf: Option<DynamicBuf>,
    sums_buf: Option<RwBuf>,
    sums_staging: Option<ReadbackBuf>,
    current: Option<Arc<GpuTex>>,
    upload_spare: Option<GpuTex>,
    staging: Option<StagingTex>,
    readback_syncs: AtomicU64,
    staging_allocs: AtomicU64,
    temp_staging_flushes: AtomicU64,
}

// SAFETY: `ID3D11Device` is free-threaded, `ID3D11Multithread` protection is enabled on the
// immediate context, and all `GpuEngine` methods require `&mut self` (or a `Mutex<GpuEngine>`).
unsafe impl Send for GpuEngine {}

fn compile_cs(device: &ID3D11Device, source: &str) -> Result<ID3D11ComputeShader, String> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: `source` bytes and static NUL-terminated entry/target strings outlive the call.
    let hr = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(c"main".as_ptr().cast()),
            PCSTR(c"cs_5_0".as_ptr().cast()),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(err) = hr {
        let detail = errors
            .map(|blob| {
                // SAFETY: `blob` buffer is valid for `GetBufferSize()` bytes.
                let bytes = unsafe {
                    std::slice::from_raw_parts(
                        blob.GetBufferPointer().cast::<u8>(),
                        blob.GetBufferSize(),
                    )
                };
                String::from_utf8_lossy(bytes).into_owned()
            })
            .unwrap_or_else(|| err.to_string());
        return Err(format!("HLSL compile error: {detail}"));
    }
    let blob = code.ok_or_else(|| "D3DCompile returned no bytecode".to_owned())?;
    // SAFETY: `blob` bytecode is valid for `GetBufferSize()` bytes.
    let bytecode = unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    };
    let mut shader: Option<ID3D11ComputeShader> = None;
    // SAFETY: valid device and compiled CS bytecode.
    unsafe {
        device
            .CreateComputeShader(bytecode, None, Some(&mut shader))
            .map_err(|e| format!("CreateComputeShader failed: {e}"))?;
    }
    shader.ok_or_else(|| "CreateComputeShader returned null".to_owned())
}

fn create_structured_srv(
    device: &ID3D11Device,
    buf: &ID3D11Buffer,
    count: u32,
) -> Result<ID3D11ShaderResourceView, String> {
    let mut desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D_SRV_DIMENSION_BUFFER,
        ..Default::default()
    };
    desc.Anonymous.Buffer.Anonymous1.FirstElement = 0;
    desc.Anonymous.Buffer.Anonymous2.NumElements = count;
    let mut srv = None;
    // SAFETY: valid device, buffer, and SRV descriptor.
    unsafe {
        device
            .CreateShaderResourceView(buf, Some(&desc), Some(&mut srv))
            .map_err(|e| format!("CreateShaderResourceView failed: {e}"))?;
    }
    srv.ok_or_else(|| "CreateShaderResourceView returned null".to_owned())
}

fn create_structured_uav(
    device: &ID3D11Device,
    buf: &ID3D11Buffer,
    count: u32,
) -> Result<ID3D11UnorderedAccessView, String> {
    let mut desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D11_UAV_DIMENSION_BUFFER,
        ..Default::default()
    };
    desc.Anonymous.Buffer = D3D11_BUFFER_UAV {
        FirstElement: 0,
        NumElements: count,
        Flags: 0,
    };
    let mut uav = None;
    // SAFETY: valid device, buffer, and UAV descriptor.
    unsafe {
        device
            .CreateUnorderedAccessView(buf, Some(&desc), Some(&mut uav))
            .map_err(|e| format!("CreateUnorderedAccessView failed: {e}"))?;
    }
    uav.ok_or_else(|| "CreateUnorderedAccessView returned null".to_owned())
}

fn create_dynamic_buf(
    device: &ID3D11Device,
    count: usize,
    stride: u32,
) -> Result<DynamicBuf, String> {
    let capacity = count.max(1);
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: (capacity as u32) * stride,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
        StructureByteStride: stride,
    };
    let mut buf = None;
    // SAFETY: valid buffer descriptor.
    unsafe {
        device
            .CreateBuffer(&desc, None, Some(&mut buf))
            .map_err(|e| format!("CreateBuffer(dynamic) failed: {e}"))?;
    }
    let buf = buf.ok_or_else(|| "CreateBuffer(dynamic) returned null".to_owned())?;
    let srv = create_structured_srv(device, &buf, capacity as u32)?;
    Ok(DynamicBuf {
        capacity,
        stride,
        buf,
        srv,
    })
}

fn create_rw_buf(device: &ID3D11Device, count: usize, stride: u32) -> Result<RwBuf, String> {
    let capacity = count.max(1);
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: (capacity as u32) * stride,
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_UNORDERED_ACCESS.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
        StructureByteStride: stride,
    };
    let mut buf = None;
    // SAFETY: valid buffer descriptor.
    unsafe {
        device
            .CreateBuffer(&desc, None, Some(&mut buf))
            .map_err(|e| format!("CreateBuffer(rw) failed: {e}"))?;
    }
    let buf = buf.ok_or_else(|| "CreateBuffer(rw) returned null".to_owned())?;
    let srv = create_structured_srv(device, &buf, capacity as u32)?;
    let uav = create_structured_uav(device, &buf, capacity as u32)?;
    Ok(RwBuf {
        capacity,
        stride,
        buf,
        srv,
        uav,
    })
}

fn create_readback_buf(device: &ID3D11Device, count: usize) -> Result<ReadbackBuf, String> {
    let capacity = count.max(1);
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: (capacity as u32) * 4,
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    let mut buf = None;
    // SAFETY: valid staging buffer descriptor.
    unsafe {
        device
            .CreateBuffer(&desc, None, Some(&mut buf))
            .map_err(|e| format!("CreateBuffer(staging) failed: {e}"))?;
    }
    let buf = buf.ok_or_else(|| "CreateBuffer(staging) returned null".to_owned())?;
    Ok(ReadbackBuf { capacity, buf })
}

fn upload_slice<T: Copy>(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    slot: &mut Option<DynamicBuf>,
    data: &[T],
) -> Result<ID3D11ShaderResourceView, String> {
    let stride = size_of::<T>() as u32;
    let need = data.len().max(1);
    let grow = slot
        .as_ref()
        .is_none_or(|b| b.capacity < need || b.stride != stride);
    if grow {
        let cap = need.next_power_of_two().max(64);
        *slot = Some(create_dynamic_buf(device, cap, stride)?);
    }
    let dyn_buf = slot.as_ref().expect("allocated above");
    if !data.is_empty() {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `dyn_buf.buf` was created with `D3D11_USAGE_DYNAMIC` and `CPU_ACCESS_WRITE`.
        unsafe {
            context
                .Map(
                    &dyn_buf.buf,
                    0,
                    D3D11_MAP_WRITE_DISCARD,
                    0,
                    Some(&mut mapped),
                )
                .map_err(|e| format!("Map(dynamic) failed: {e}"))?;
            ptr::copy_nonoverlapping(
                data.as_ptr().cast::<u8>(),
                mapped.pData.cast::<u8>(),
                std::mem::size_of_val(data),
            );
            context.Unmap(&dyn_buf.buf, 0);
        }
    }
    Ok(dyn_buf.srv.clone())
}

fn create_staging_tex(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<ID3D11Texture2D, String> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut tex = None;
    // SAFETY: valid staging texture descriptor.
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut tex))
            .map_err(|e| format!("CreateTexture2D(staging) failed: {e}"))?;
    }
    tex.ok_or_else(|| "CreateTexture2D(staging) returned null".to_owned())
}

fn ensure_rw_buf<'a>(
    device: &ID3D11Device,
    slot: &'a mut Option<RwBuf>,
    need: usize,
    stride: u32,
) -> Result<&'a RwBuf, String> {
    let need = need.max(1);
    let grow = slot
        .as_ref()
        .is_none_or(|b| b.capacity < need || b.stride != stride);
    if grow {
        // Avoid doubling large buffers unnecessarily; round small buffers to power-of-two
        // and larger ones to 4096-element granularity.
        let cap = if need <= 4096 {
            need.next_power_of_two().max(256)
        } else {
            need.next_multiple_of(4096)
        };
        *slot = Some(create_rw_buf(device, cap, stride)?);
    }
    Ok(slot.as_ref().expect("allocated above"))
}

fn readback_u32(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    src: &ID3D11Buffer,
    staging_slot: &mut Option<ReadbackBuf>,
    count: usize,
) -> Result<Vec<u32>, String> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let grow = staging_slot.as_ref().is_none_or(|s| s.capacity < count);
    if grow {
        let cap = count.next_power_of_two().max(256);
        *staging_slot = Some(create_readback_buf(device, cap)?);
    }
    let staging = staging_slot.as_ref().expect("allocated above");
    let src_box = D3D11_BOX {
        left: 0,
        top: 0,
        front: 0,
        right: (count as u32) * 4,
        bottom: 1,
        back: 1,
    };
    let mut out = vec![0u32; count];
    // SAFETY: `staging.buf` has capacity >= `count` u32s and `D3D11_CPU_ACCESS_READ`.
    unsafe {
        context.CopySubresourceRegion(&staging.buf, 0, 0, 0, 0, src, 0, Some(&src_box));
        let mapped = map_read_staging(context, &staging.buf, "readback")?;
        ptr::copy_nonoverlapping(mapped.pData.cast::<u32>(), out.as_mut_ptr(), count);
        context.Unmap(&staging.buf, 0);
    }
    Ok(out)
}

fn create_frame_tex(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView), String> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut tex = None;
    let mut srv = None;
    // SAFETY: valid texture2d descriptor.
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut tex))
            .map_err(|e| format!("CreateTexture2D(frame) failed: {e}"))?;
        let tex = tex.ok_or_else(|| "CreateTexture2D(frame) returned null".to_owned())?;
        device
            .CreateShaderResourceView(&tex, None, Some(&mut srv))
            .map_err(|e| format!("CreateShaderResourceView(frame) failed: {e}"))?;
        let srv = srv.ok_or_else(|| "CreateShaderResourceView(frame) returned null".to_owned())?;
        Ok((tex, srv))
    }
}

impl GpuEngine {
    /// Creates a standalone hardware D3D11 compute engine (for tests, CLI, and benchmarks).
    pub(crate) fn new_standalone(main: &SquadBank, support: &SquadBank) -> Result<Self, String> {
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut device = None;
        let mut context = None;
        let mut level = D3D_FEATURE_LEVEL::default();
        // SAFETY: standard D3D11 hardware device creation.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut level),
                Some(&mut context),
            )
            .map_err(|e| format!("D3D11CreateDevice failed: {e}"))?;
        }
        let device = device.ok_or_else(|| "D3D11CreateDevice returned null device".to_owned())?;
        let context =
            context.ok_or_else(|| "D3D11CreateDevice returned null context".to_owned())?;
        Self::new_on_device(device, context, main, support)
    }

    /// Attaches a compute engine to an existing D3D11 device (e.g. `windows-capture`'s device)
    /// for zero-copy GPU-resident processing.
    pub(crate) fn new_on_device(
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        main: &SquadBank,
        support: &SquadBank,
    ) -> Result<Self, String> {
        // Protect the shared immediate context against concurrent calls from `windows-capture`,
        // the watch thread, and on-demand readback callers.
        enable_multithread_protection(&context);

        let diff_cs = compile_cs(&device, DIFF_HLSL)?;
        let extract_cs = compile_cs(&device, EXTRACT_HLSL)?;
        let match_cs = compile_cs(&device, MATCH_HLSL)?;

        let cb_desc = D3D11_BUFFER_DESC {
            ByteWidth: size_of::<DiffParams>() as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut diff_cb = None;
        // SAFETY: valid constant buffer descriptor.
        unsafe {
            device
                .CreateBuffer(&cb_desc, None, Some(&mut diff_cb))
                .map_err(|e| format!("CreateBuffer(cb) failed: {e}"))?;
        }
        let diff_cb = diff_cb.ok_or_else(|| "CreateBuffer(cb) returned null".to_owned())?;
        let diff_out = create_rw_buf(&device, 1, 4)?;
        let diff_staging = create_readback_buf(&device, 1)?;

        // Upload concatenated face templates (Main followed by Support) once into immutable VRAM.
        let mut all_templates =
            Vec::with_capacity(main.packed_gpu.len() + support.packed_gpu.len());
        all_templates.extend_from_slice(&main.packed_gpu);
        all_templates.extend_from_slice(&support.packed_gpu);
        let tmpl_desc = D3D11_BUFFER_DESC {
            ByteWidth: (all_templates.len().max(1) * 4) as u32,
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
            StructureByteStride: 4,
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: all_templates.as_ptr().cast::<c_void>(),
            SysMemPitch: 0,
            SysMemSlicePitch: 0,
        };
        let mut templates_buf = None;
        // SAFETY: `all_templates` outlives `CreateBuffer`.
        unsafe {
            device
                .CreateBuffer(&tmpl_desc, Some(&init), Some(&mut templates_buf))
                .map_err(|e| format!("CreateBuffer(templates) failed: {e}"))?;
        }
        let templates_buf =
            templates_buf.ok_or_else(|| "CreateBuffer(templates) returned null".to_owned())?;
        let templates_srv =
            create_structured_srv(&device, &templates_buf, all_templates.len().max(1) as u32)?;

        let adapter = adapter_name(&device);
        Ok(Self {
            device,
            context,
            adapter_name: adapter,
            diff_cs,
            extract_cs,
            match_cs,
            diff_cb,
            diff_out,
            diff_staging,
            _templates_buf: templates_buf,
            templates_srv,
            main_count: main.students.len() as u32,
            support_offset: main.students.len() as u32,
            patch_jobs_buf: None,
            patches_buf: None,
            match_jobs_buf: None,
            cand_indices_buf: None,
            sums_buf: None,
            sums_staging: None,
            current: None,
            upload_spare: None,
            staging: None,
            readback_syncs: AtomicU64::new(0),
            staging_allocs: AtomicU64::new(0),
            temp_staging_flushes: AtomicU64::new(0),
        })
    }

    /// Human-readable DXGI adapter name for this engine's D3D11 device.
    pub fn adapter_name(&self) -> Option<&str> {
        self.adapter_name.as_deref()
    }

    /// Flushes deferred D3D11 destructions and asks DXGI to trim driver-retained scratch
    /// memory (internal upload/staging pools) so Private Bytes stay minimal.
    pub fn trim(&self) {
        trim_d3d11_device(&self.device, &self.context);
    }

    /// Total number of `Map(D3D11_MAP_READ)` GPU readback barriers executed by this engine
    /// since creation (used by tests and benchmarks).
    pub fn readback_sync_count(&self) -> u64 {
        self.readback_syncs.load(Ordering::Relaxed)
    }

    /// Total number of ROI staging textures allocated by `acquire_staging` since creation.
    pub fn staging_alloc_count(&self) -> u64 {
        self.staging_allocs.load(Ordering::Relaxed)
    }

    /// Total number of temporary ROI staging textures dropped and flushed since creation.
    pub fn temp_staging_flush_count(&self) -> u64 {
        self.temp_staging_flushes.load(Ordering::Relaxed)
    }

    /// Returns whether this engine shares the same underlying D3D11 device as `other`.
    pub(crate) fn same_device(&self, other: &ID3D11Device) -> bool {
        &self.device == other
    }

    /// Current GPU-resident frame dimensions, if any frame has been accepted.
    pub(crate) fn frame_dimensions(&self) -> Option<(u32, u32)> {
        self.current.as_ref().map(|f| (f.width, f.height))
    }

    /// Releases transient staging and compute scratch buffers and trims DXGI driver pools
    /// while keeping the resident current frame intact (e.g. when paused or idle).
    pub fn trim_scratch(&mut self) {
        self.upload_spare = None;
        self.staging = None;
        self.patches_buf = None;
        self.sums_buf = None;
        self.sums_staging = None;
        self.trim();
    }

    /// Releases resident frames, staging textures, and transient scratch buffers (e.g. when
    /// the game window closes).
    pub(crate) fn clear_frame(&mut self) {
        self.current = None;
        self.trim_scratch();
    }

    /// Approximate CPU-side and staging bytes retained by this GPU engine.
    pub fn retained_cpu_bytes(&self) -> (usize, usize) {
        let staging = self
            .staging
            .as_ref()
            .map_or(0, |s| s.width as usize * s.height as usize * 4);
        (0, staging)
    }

    /// Accepts an incoming GPU-resident texture from the async WGC capture pipeline, runs
    /// `diff_cs` scoped to `areas` (or the full frame when `areas` is empty or cannot be
    /// mapped onto the frame) against the last-inspected resident texture on the watch thread,
    /// promotes `incoming` to current, and returns `(changed, previous_texture)`.
    pub(crate) fn accept_incoming_in_areas(
        &mut self,
        incoming: Arc<GpuTex>,
        areas: &[(Area, Anchor)],
    ) -> Result<(bool, Option<Arc<GpuTex>>), String> {
        let Some(prev) = self.current.take() else {
            self.current = Some(incoming);
            return Ok((true, None));
        };
        if prev.width != incoming.width || prev.height != incoming.height {
            self.current = Some(incoming);
            drop(prev);
            self.trim();
            return Ok((true, None));
        }
        let rects = resolve_diff_rects_at((incoming.width, incoming.height), areas);
        let changed = self.dispatch_diff_srvs(
            &incoming.srv,
            &prev.srv,
            incoming.width,
            incoming.height,
            &rects,
        )?;
        self.current = Some(incoming);
        Ok((changed, Some(prev)))
    }

    /// Uploads a CPU `RgbImage` into a GPU texture and runs full-frame GPU diff against the
    /// previous resident frame. Returns `Ok(true)` if changed or first frame.
    pub fn ingest_rgb(&mut self, frame: &RgbImage) -> Result<bool, String> {
        self.ingest_rgb_in_areas(frame, &[])
    }

    /// Uploads a CPU `RgbImage` into a GPU texture and runs GPU diff scoped to measured-screen
    /// `areas` (or the full frame when `areas` is empty) against the previous resident frame.
    pub fn ingest_rgb_in_areas(
        &mut self,
        frame: &RgbImage,
        areas: &[(Area, Anchor)],
    ) -> Result<bool, String> {
        let (width, height) = frame.dimensions();
        if width == 0 || height == 0 {
            return Ok(false);
        }
        let target = match self.upload_spare.take() {
            Some(tex) if tex.width == width && tex.height == height => tex,
            Some(old) => {
                drop(old);
                self.trim();
                GpuTex::new(self.device.clone(), self.context.clone(), width, height)?
            }
            None => GpuTex::new(self.device.clone(), self.context.clone(), width, height)?,
        };

        let rgba_len = (width as usize) * (height as usize) * 4;
        let mut upload_rgba = vec![255u8; rgba_len];
        for (dst, src) in upload_rgba
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(frame.as_raw().as_chunks::<3>().0)
        {
            dst[0] = src[0];
            dst[1] = src[1];
            dst[2] = src[2];
        }
        // SAFETY: `upload_rgba` holds `width * height * 4` RGBA8 bytes matching `target.tex`.
        unsafe {
            self.context.UpdateSubresource(
                &target.tex,
                0,
                None,
                upload_rgba.as_ptr().cast(),
                width * 4,
                0,
            );
        }
        drop(upload_rgba);

        let (changed, prev) = self.accept_incoming_in_areas(Arc::new(target), areas)?;
        if let Some(prev) = prev
            && prev.width == width
            && prev.height == height
            && let Ok(owned) = Arc::try_unwrap(prev)
        {
            self.upload_spare = Some(owned);
        }
        Ok(changed)
    }

    /// Runs only the GPU diff shader on the current resident frame without re-uploading.
    /// Useful for benchmarking pure GPU-resident static-frame diff latency.
    pub fn diff_resident_frames(&self) -> Result<bool, String> {
        self.diff_resident_frames_in_areas(&[])
    }

    /// Runs only the GPU diff shader on the current resident frame scoped to measured-screen
    /// `areas` without re-uploading.
    pub fn diff_resident_frames_in_areas(&self, areas: &[(Area, Anchor)]) -> Result<bool, String> {
        let f = self
            .current
            .as_ref()
            .ok_or_else(|| "no resident frame".to_owned())?;
        let rects = resolve_diff_rects_at((f.width, f.height), areas);
        self.dispatch_diff_srvs(&f.srv, &f.srv, f.width, f.height, &rects)
    }

    fn dispatch_diff_srvs(
        &self,
        curr_srv: &ID3D11ShaderResourceView,
        prev_srv: &ID3D11ShaderResourceView,
        width: u32,
        height: u32,
        rects: &[(u32, u32, u32, u32)],
    ) -> Result<bool, String> {
        let mut packed = [[0u32; 4]; MAX_DIFF_RECTS];
        let mut count = 0usize;
        let mut max_w = 0u32;
        let mut max_h = 0u32;
        let valid_batch = !rects.is_empty()
            && rects.len() <= MAX_DIFF_RECTS
            && rects
                .iter()
                .all(|&(x0, y0, w, h)| w > 0 && h > 0 && x0 + w <= width && y0 + h <= height);
        if valid_batch {
            for &(x0, y0, w, h) in rects {
                packed[count] = [x0, y0, w, h];
                max_w = max_w.max(w);
                max_h = max_h.max(h);
                count += 1;
            }
        } else {
            packed[0] = [0, 0, width, height];
            max_w = width;
            max_h = height;
            count = 1;
        }
        let params = DiffParams {
            rects: packed,
            rect_count: count as u32,
            pad0: 0,
            pad1: 0,
            pad2: 0,
        };
        // SAFETY: `diff_cb` is a dynamic constant buffer sized for `DiffParams`, and all
        // bound SRVs/UAVs live for the duration of the dispatch and are unbound afterwards.
        let diff_flag = unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(
                    &self.diff_cb,
                    0,
                    D3D11_MAP_WRITE_DISCARD,
                    0,
                    Some(&mut mapped),
                )
                .map_err(|e| format!("Map(diff_cb) failed: {e}"))?;
            ptr::write(mapped.pData.cast::<DiffParams>(), params);
            self.context.Unmap(&self.diff_cb, 0);

            self.context
                .ClearUnorderedAccessViewUint(&self.diff_out.uav, &[0, 0, 0, 0]);
            self.context.CSSetShader(&self.diff_cs, None);
            let cbs = [Some(self.diff_cb.clone())];
            self.context.CSSetConstantBuffers(0, Some(&cbs));
            let srvs = [Some(curr_srv.clone()), Some(prev_srv.clone())];
            self.context.CSSetShaderResources(0, Some(&srvs));
            let uavs = [Some(self.diff_out.uav.clone())];
            self.context
                .CSSetUnorderedAccessViews(0, 1, Some(uavs.as_ptr()), None);

            self.context
                .Dispatch(max_w.div_ceil(16), max_h.div_ceil(16), count as u32);

            let empty_uav: [Option<ID3D11UnorderedAccessView>; 1] = [None];
            let empty_srv: [Option<ID3D11ShaderResourceView>; 2] = [None, None];
            self.context
                .CSSetUnorderedAccessViews(0, 1, Some(empty_uav.as_ptr()), None);
            self.context.CSSetShaderResources(0, Some(&empty_srv));

            self.context
                .CopyResource(&self.diff_staging.buf, &self.diff_out.buf);
            let read = map_read_staging(&self.context, &self.diff_staging.buf, "diff_staging")?;
            self.readback_syncs.fetch_add(1, Ordering::Relaxed);
            let flag = ptr::read(read.pData.cast::<u32>());
            self.context.Unmap(&self.diff_staging.buf, 0);
            flag
        };
        Ok(diff_flag != 0)
    }

    /// Persistent ROI staging budget scaled to the resident frame so high-resolution
    /// (`2560x1440`, `3072x1728`, `3840x2160`) list bands and damage columns reuse one
    /// persistent staging texture while full-screen readbacks remain temporary.
    fn persistent_staging_cap(&self) -> usize {
        let frame_bytes = self
            .current
            .as_ref()
            .map_or(0, |f| f.width as usize * f.height as usize * 4);
        (frame_bytes * 45 / 100).clamp(MIN_PERSISTENT_STAGING_BYTES, MAX_PERSISTENT_STAGING_BYTES)
    }

    /// Acquires a staging texture of at least `width x height`. Active ROI batches within
    /// `persistent_staging_cap` reuse a persistent staging texture; larger one-off readbacks
    /// return a temporary texture that is released immediately after mapping.
    fn acquire_staging(
        &mut self,
        width: u32,
        height: u32,
    ) -> Result<(ID3D11Texture2D, bool), String> {
        let cap = self.persistent_staging_cap();
        let bytes = width as usize * height as usize * 4;
        if bytes > cap {
            self.staging_allocs.fetch_add(1, Ordering::Relaxed);
            return Ok((create_staging_tex(&self.device, width, height)?, true));
        }
        let grow = self
            .staging
            .as_ref()
            .is_none_or(|s| s.width < width || s.height < height);
        if grow {
            let new_w = self.staging.as_ref().map_or(width, |s| s.width.max(width));
            let new_h = self
                .staging
                .as_ref()
                .map_or(height, |s| s.height.max(height));
            let combined_bytes = new_w as usize * new_h as usize * 4;
            // If combining past and current dimensions exceeds the persistent cap, replace
            // the persistent staging texture with the exact requested size instead of
            // churning a temporary texture every frame.
            let (alloc_w, alloc_h) = if combined_bytes <= cap {
                (new_w, new_h)
            } else {
                (width, height)
            };
            let tex = create_staging_tex(&self.device, alloc_w, alloc_h)?;
            self.staging_allocs.fetch_add(1, Ordering::Relaxed);
            self.staging = Some(StagingTex {
                width: alloc_w,
                height: alloc_h,
                tex,
            });
        }
        Ok((
            self.staging.as_ref().expect("allocated above").tex.clone(),
            false,
        ))
    }

    /// Copies `(left, top, width, height)` of the latest GPU-resident frame into the staging
    /// texture, maps it with a single non-blocking `Map(D3D11_MAP_READ)` barrier, and passes
    /// a zero-copy `MappedRgba` view to `f` before unmapping via RAII guard.
    pub(crate) fn with_mapped_roi<R>(
        &mut self,
        (left, top, width, height): (u32, u32, u32, u32),
        f: impl FnOnce(MappedRgba<'_>) -> R,
    ) -> Result<R, String> {
        let (frame_tex, fw, fh) = {
            let cur = self
                .current
                .as_ref()
                .ok_or_else(|| "no resident frame".to_owned())?;
            (cur.tex.clone(), cur.width, cur.height)
        };
        if width == 0 || height == 0 || left + width > fw || top + height > fh {
            return Err("ROI out of resident frame bounds".to_owned());
        }
        let (staging, temporary) = self.acquire_staging(width, height)?;
        let src_box = D3D11_BOX {
            left,
            top,
            front: 0,
            right: left + width,
            bottom: top + height,
            back: 1,
        };
        let result = {
            // SAFETY: `staging` is at least `width x height` RGBA8 with `D3D11_CPU_ACCESS_READ`.
            let mapped = unsafe {
                self.context.CopySubresourceRegion(
                    &staging,
                    0,
                    0,
                    0,
                    0,
                    &frame_tex,
                    0,
                    Some(&src_box),
                );
                map_read_staging(&self.context, &staging, "roi staging")?
            };
            self.readback_syncs.fetch_add(1, Ordering::Relaxed);
            let _guard = StagingMapGuard {
                context: &self.context,
                staging: &staging,
            };
            let pitch = mapped.RowPitch as usize;
            // SAFETY: D3D11 guarantees `mapped.pData` is valid for at least
            // `(height - 1) * pitch + width * 4` bytes until `Unmap` runs on `_guard` drop.
            let slice_len = (height as usize - 1) * pitch + width as usize * 4;
            let data = unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), slice_len) };
            f(MappedRgba {
                data,
                pitch,
                width,
                height,
            })
        };
        drop(staging);
        if temporary {
            self.temp_staging_flushes.fetch_add(1, Ordering::Relaxed);
            // SAFETY: flushing allows D3D11 to reclaim the dropped staging texture immediately.
            unsafe { self.context.Flush() };
        }
        Ok(result)
    }

    /// Reads back a sub-rectangle `(left, top, width, height)` of the latest GPU-resident
    /// frame into an `RgbImage` without copying the full screen.
    pub(crate) fn read_roi_rgb(
        &mut self,
        (left, top, width, height): (u32, u32, u32, u32),
    ) -> Result<RgbImage, String> {
        let (frame_tex, fw, fh) = {
            let f = self
                .current
                .as_ref()
                .ok_or_else(|| "no resident frame".to_owned())?;
            (f.tex.clone(), f.width, f.height)
        };
        if width == 0 || height == 0 || left + width > fw || top + height > fh {
            return Err("ROI out of resident frame bounds".to_owned());
        }
        let (staging, temporary) = self.acquire_staging(width, height)?;
        let src_box = D3D11_BOX {
            left,
            top,
            front: 0,
            right: left + width,
            bottom: top + height,
            back: 1,
        };
        // SAFETY: `staging` is at least `width x height` RGBA8 with `D3D11_CPU_ACCESS_READ`.
        let rgb = unsafe {
            self.context
                .CopySubresourceRegion(&staging, 0, 0, 0, 0, &frame_tex, 0, Some(&src_box));
            let mapped = map_read_staging(&self.context, &staging, "roi staging")?;
            self.readback_syncs.fetch_add(1, Ordering::Relaxed);
            let rgb = copy_rgba_to_rgb(
                mapped.pData.cast::<u8>(),
                mapped.RowPitch as usize,
                0,
                0,
                width as usize,
                height as usize,
            );
            self.context.Unmap(&staging, 0);
            rgb
        };
        drop(staging);
        if temporary {
            self.temp_staging_flushes.fetch_add(1, Ordering::Relaxed);
            // SAFETY: flushing allows D3D11 to reclaim the dropped staging texture immediately.
            unsafe { self.context.Flush() };
        }
        RgbImage::from_raw(width, height, rgb).ok_or_else(|| "ROI buffer size mismatch".to_owned())
    }

    /// Scale of the current GPU-resident frame relative to the measured screen.
    pub(crate) fn frame_scale(&self) -> Option<f32> {
        let (w, h) = self.frame_dimensions()?;
        screen_scale(w, h)
    }

    /// Reads back multiple sub-rectangles of the latest GPU-resident frame with a single
    /// `Map(D3D11_MAP_READ)` synchronization barrier.
    pub(crate) fn read_rois_rgb(
        &mut self,
        rects: &[(u32, u32, u32, u32)],
    ) -> Result<Vec<RgbImage>, String> {
        if rects.is_empty() {
            return Ok(Vec::new());
        }
        let (frame_tex, fw, fh) = {
            let f = self
                .current
                .as_ref()
                .ok_or_else(|| "no resident frame".to_owned())?;
            (f.tex.clone(), f.width, f.height)
        };
        // Pack rectangles into rows capped at `max_row_w` inside the reusable staging texture.
        let max_row_w = fw.max(2048);
        let mut placements: Vec<(u32, u32, u32, u32)> = Vec::with_capacity(rects.len());
        let (mut cur_x, mut cur_y, mut row_h, mut total_w) = (0u32, 0u32, 0u32, 0u32);
        for &(left, top, w, h) in rects {
            if w == 0 || h == 0 || left + w > fw || top + h > fh {
                return Err("ROI out of resident frame bounds".to_owned());
            }
            if cur_x > 0 && cur_x + w > max_row_w {
                cur_y += row_h;
                cur_x = 0;
                row_h = 0;
            }
            placements.push((cur_x, cur_y, w, h));
            cur_x += w;
            total_w = total_w.max(cur_x);
            row_h = row_h.max(h);
        }
        let total_h = cur_y + row_h;
        let (staging, temporary) = self.acquire_staging(total_w, total_h)?;

        let mut out = Vec::with_capacity(rects.len());
        // SAFETY: `staging` is at least `total_w x total_h` RGBA8 with `D3D11_CPU_ACCESS_READ`,
        // and all `placements` are non-overlapping inside `(0..total_w, 0..total_h)`.
        unsafe {
            for (&(left, top, w, h), &(dx, dy, _, _)) in rects.iter().zip(&placements) {
                let src_box = D3D11_BOX {
                    left,
                    top,
                    front: 0,
                    right: left + w,
                    bottom: top + h,
                    back: 1,
                };
                self.context.CopySubresourceRegion(
                    &staging,
                    0,
                    dx,
                    dy,
                    0,
                    &frame_tex,
                    0,
                    Some(&src_box),
                );
            }
            let mapped = map_read_staging(&self.context, &staging, "batch roi staging")?;
            self.readback_syncs.fetch_add(1, Ordering::Relaxed);
            let pitch = mapped.RowPitch as usize;
            let base = mapped.pData.cast::<u8>();
            for &(dx, dy, w, h) in &placements {
                let rgb = copy_rgba_to_rgb(
                    base,
                    pitch,
                    dx as usize,
                    dy as usize,
                    w as usize,
                    h as usize,
                );
                out.push(
                    RgbImage::from_raw(w, h, rgb)
                        .ok_or_else(|| "ROI buffer size mismatch".to_owned())?,
                );
            }
            self.context.Unmap(&staging, 0);
        }
        drop(staging);
        if temporary {
            self.temp_staging_flushes.fetch_add(1, Ordering::Relaxed);
            // SAFETY: flushing allows D3D11 to reclaim the dropped staging texture immediately.
            unsafe { self.context.Flush() };
        }
        Ok(out)
    }

    /// Resolves a measured-screen `area` (shifted horizontally by `shift` and anchored vertically
    /// to `anchor`) into pixel bounds.
    pub(crate) fn area_rect_at(
        &self,
        area: Area,
        shift: f32,
        anchor: Anchor,
    ) -> Option<(u32, u32, u32, u32)> {
        let size = self.frame_dimensions()?;
        let sc = screen_scale(size.0, size.1)?;
        let (x0, y0) = spot_at(size, sc, (area.0 + shift, area.1), anchor);
        let (x1, y1) = spot_at(size, sc, (area.2 + shift, area.3), anchor);
        let (x0, y0, x1, y1) = (x0.round(), y0.round(), x1.round(), y1.round());
        let inside = x0 >= 0.0
            && y0 >= 0.0
            && x1 <= size.0 as f32
            && y1 <= size.1 as f32
            && x1 > x0
            && y1 > y0;
        inside.then_some((x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32))
    }

    /// Resolves a measured-screen `area` (shifted horizontally by `shift`) into pixel bounds.
    pub(crate) fn area_rect(&self, area: Area, shift: f32) -> Option<(u32, u32, u32, u32)> {
        self.area_rect_at(area, shift, Anchor::Middle)
    }

    /// Reads back multiple measured-screen areas in one GPU sync.
    pub(crate) fn crop_areas(&mut self, areas: &[(Area, f32)]) -> Option<Vec<RgbImage>> {
        let mut rects = Vec::with_capacity(areas.len());
        for &(area, shift) in areas {
            rects.push(self.area_rect(area, shift)?);
        }
        self.read_rois_rgb(&rects).ok()
    }

    /// Reads back multiple anchored measured-screen areas in one GPU sync, returning `None` for
    /// any area that falls outside the resident frame bounds without failing the remaining areas.
    pub(crate) fn crop_areas_opt_at(
        &mut self,
        areas: &[(Area, f32, Anchor)],
    ) -> Vec<Option<RgbImage>> {
        let mut out = vec![None; areas.len()];
        let mut indices = Vec::with_capacity(areas.len());
        let mut rects = Vec::with_capacity(areas.len());
        for (idx, &(area, shift, anchor)) in areas.iter().enumerate() {
            if let Some(rect) = self.area_rect_at(area, shift, anchor) {
                indices.push(idx);
                rects.push(rect);
            }
        }
        if rects.is_empty() {
            return out;
        }
        if let Ok(images) = self.read_rois_rgb(&rects) {
            for (idx, img) in indices.into_iter().zip(images) {
                out[idx] = Some(img);
            }
        }
        out
    }

    /// Reads back multiple measured-screen areas in one GPU sync, returning `None` for any
    /// area that falls outside the resident frame bounds without failing the remaining areas.
    pub(crate) fn crop_areas_opt(&mut self, areas: &[(Area, f32)]) -> Vec<Option<RgbImage>> {
        let anchored: Vec<(Area, f32, Anchor)> = areas
            .iter()
            .map(|&(area, shift)| (area, shift, Anchor::Middle))
            .collect();
        self.crop_areas_opt_at(&anchored)
    }

    /// Reads back an anchored measured-screen `area` (shifted by `shift` horizontally) from the
    /// latest GPU-resident frame as an `RgbImage`.
    pub(crate) fn crop_area_at(
        &mut self,
        area: Area,
        shift: f32,
        anchor: Anchor,
    ) -> Option<RgbImage> {
        let rect = self.area_rect_at(area, shift, anchor)?;
        self.read_roi_rgb(rect).ok()
    }

    /// Reads back a measured-screen `area` (shifted by `shift` horizontally) from the latest
    /// GPU-resident frame as an `RgbImage`.
    pub(crate) fn crop_area(&mut self, area: Area, shift: f32) -> Option<RgbImage> {
        self.crop_area_at(area, shift, Anchor::Middle)
    }

    /// Reads back the entire latest GPU-resident frame as an `RgbImage` on demand
    /// (for MCP screenshot capture). Returns `Ok(None)` when no frame is resident.
    pub fn readback_full_rgb(&mut self) -> Result<Option<RgbImage>, String> {
        let Some(tex) = self.current.as_ref() else {
            return Ok(None);
        };
        let img = tex.readback_full_rgb()?;
        self.readback_syncs.fetch_add(1, Ordering::Relaxed);
        Ok(Some(img))
    }

    /// Reads back the entire latest GPU-resident frame as tightly packed RGBA8 bytes + `(w, h)`
    /// on demand (for PNG/JPEG encoding in MCP tools).
    pub fn readback_full_rgba(&mut self) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
        let Some(tex) = self.current.as_ref() else {
            return Ok(None);
        };
        let rgba = tex.readback_full_rgba()?;
        self.readback_syncs.fetch_add(1, Ordering::Relaxed);
        Ok(Some(rgba))
    }

    /// Resolves a batch of face queries on the latest GPU-resident frame in two GPU passes:
    /// Stage 1 evaluates all `NEAR_BY` (27) patches for all queries against all students in
    /// each query's squad; empty slots are rejected immediately; Stage 2 evaluates `FARTHER`
    /// (343) patches only for unresolved queries that have candidates within `FACE_FAR`.
    pub(crate) fn match_faces(
        &mut self,
        main: &SquadBank,
        support: &SquadBank,
        scale: f32,
        queries: &[FaceQuery],
    ) -> Result<Vec<Option<i64>>, String> {
        if queries.is_empty() {
            return Ok(Vec::new());
        }
        let (frame_srv, frame_size) = {
            let f = self
                .current
                .as_ref()
                .ok_or_else(|| "no resident frame".to_owned())?;
            (f.srv.clone(), (f.width, f.height))
        };

        let mut results: Vec<Option<i64>> = vec![None; queries.len()];

        // Stage 1: NEAR_BY across all valid queries in one GPU dispatch.
        let mut patch_jobs: Vec<PatchJob> = Vec::with_capacity(queries.len() * 27);
        let mut match_jobs: Vec<MatchJob> = Vec::with_capacity(queries.len());
        let mut active_queries: Vec<usize> = Vec::with_capacity(queries.len());
        let mut out_offset = 0u32;
        let mut max_students = 0u32;

        for (qi, q) in queries.iter().enumerate() {
            let bank = match q.squad {
                Squad::Main => main,
                Squad::Support => support,
            };
            let r0 = q.rows.start.max(FACE_Y0);
            let r1 = q.rows.end.min(FACE_Y1);
            if r0 >= r1 || bank.students.is_empty() {
                continue;
            }
            let patch_start = patch_jobs.len() as u32;
            if !push_patch_jobs(&mut patch_jobs, frame_size, scale, q, r0..r1, &NEAR_BY) {
                patch_jobs.truncate(patch_start as usize);
                continue;
            }
            let patch_count = patch_jobs.len() as u32 - patch_start;
            let (tmpl_offset, tmpl_count) = match q.squad {
                Squad::Main => (0u32, self.main_count),
                Squad::Support => (self.support_offset, bank.students.len() as u32),
            };
            let p_start = (r0 - FACE_Y0) * FACE_ROI_W as u32;
            let p_end = (r1 - FACE_Y0) * FACE_ROI_W as u32;
            match_jobs.push(MatchJob {
                patch_start,
                patch_count,
                tmpl_offset,
                tmpl_count,
                p_start,
                p_end,
                out_offset,
                use_cand_list: 0,
            });
            out_offset += tmpl_count;
            max_students = max_students.max(tmpl_count);
            active_queries.push(qi);
        }

        if match_jobs.is_empty() {
            return Ok(results);
        }

        let near_sums = self.run_extract_and_match(
            &frame_srv,
            &patch_jobs,
            &match_jobs,
            &[],
            out_offset as usize,
            max_students,
        )?;

        // Check Stage 1 winners and gather Stage 2 candidates (skipping empty slots immediately).
        struct FartherTask {
            qi: usize,
            local_indices: Vec<usize>,
        }
        let mut farther_tasks: Vec<FartherTask> = Vec::new();
        for (mi, &qi) in active_queries.iter().enumerate() {
            let q = &queries[qi];
            let bank = match q.squad {
                Squad::Main => main,
                Squad::Support => support,
            };
            let job = &match_jobs[mi];
            let slice =
                &near_sums[job.out_offset as usize..(job.out_offset + job.tmpl_count) as usize];
            let dists = slice
                .iter()
                .enumerate()
                .map(|(s, &sum)| sum as f32 / bank.channel_count(s, &q.rows) as f32);
            if let Some(at) = clear(dists, FACE_NEAR) {
                results[qi] = Some(bank.students[at]);
                continue;
            }
            let may_be: Vec<usize> = slice
                .iter()
                .enumerate()
                .filter(|&(s, &sum)| {
                    (sum as f32 / bank.channel_count(s, &q.rows) as f32) <= FACE_FAR
                })
                .map(|(s, _)| s)
                .collect();
            if !may_be.is_empty() {
                farther_tasks.push(FartherTask {
                    qi,
                    local_indices: may_be,
                });
            }
        }

        if farther_tasks.is_empty() {
            return Ok(results);
        }

        // Stage 2: FARTHER (343 patches) only for unresolved slots with `may_be` candidates.
        patch_jobs.clear();
        match_jobs.clear();
        let mut cand_indices: Vec<u32> = Vec::new();
        let mut active_farther: Vec<usize> = Vec::new();
        let mut far_out_offset = 0u32;
        let mut far_max_cands = 0u32;

        for (ti, task) in farther_tasks.iter().enumerate() {
            let q = &queries[task.qi];
            let r0 = q.rows.start.max(FACE_Y0);
            let r1 = q.rows.end.min(FACE_Y1);
            let patch_start = patch_jobs.len() as u32;
            if !push_patch_jobs(&mut patch_jobs, frame_size, scale, q, r0..r1, &FARTHER) {
                patch_jobs.truncate(patch_start as usize);
                continue;
            }
            let patch_count = patch_jobs.len() as u32 - patch_start;
            let squad_base = match q.squad {
                Squad::Main => 0u32,
                Squad::Support => self.support_offset,
            };
            let tmpl_offset = cand_indices.len() as u32;
            for &local in &task.local_indices {
                cand_indices.push(squad_base + local as u32);
            }
            let tmpl_count = task.local_indices.len() as u32;
            let p_start = (r0 - FACE_Y0) * FACE_ROI_W as u32;
            let p_end = (r1 - FACE_Y0) * FACE_ROI_W as u32;
            match_jobs.push(MatchJob {
                patch_start,
                patch_count,
                tmpl_offset,
                tmpl_count,
                p_start,
                p_end,
                out_offset: far_out_offset,
                use_cand_list: 1,
            });
            far_out_offset += tmpl_count;
            far_max_cands = far_max_cands.max(tmpl_count);
            active_farther.push(ti);
        }

        if match_jobs.is_empty() {
            return Ok(results);
        }

        let far_sums = self.run_extract_and_match(
            &frame_srv,
            &patch_jobs,
            &match_jobs,
            &cand_indices,
            far_out_offset as usize,
            far_max_cands,
        )?;

        for (mi, &ti) in active_farther.iter().enumerate() {
            let task = &farther_tasks[ti];
            let q = &queries[task.qi];
            let bank = match q.squad {
                Squad::Main => main,
                Squad::Support => support,
            };
            let job = &match_jobs[mi];
            let slice =
                &far_sums[job.out_offset as usize..(job.out_offset + job.tmpl_count) as usize];
            let dists = slice.iter().enumerate().map(|(ci, &sum)| {
                let local = task.local_indices[ci];
                sum as f32 / bank.channel_count(local, &q.rows) as f32
            });
            if let Some(ci) = clear(dists, FACE_NEAR) {
                results[task.qi] = Some(bank.students[task.local_indices[ci]]);
            }
        }

        Ok(results)
    }

    fn run_extract_and_match(
        &mut self,
        frame_srv: &ID3D11ShaderResourceView,
        patch_jobs: &[PatchJob],
        match_jobs: &[MatchJob],
        cand_indices: &[u32],
        total_sums: usize,
        max_students: u32,
    ) -> Result<Vec<u32>, String> {
        let pjobs_srv = upload_slice(
            &self.device,
            &self.context,
            &mut self.patch_jobs_buf,
            patch_jobs,
        )?;
        let mjobs_srv = upload_slice(
            &self.device,
            &self.context,
            &mut self.match_jobs_buf,
            match_jobs,
        )?;
        let dummy_cands = [0u32];
        let cand_slice = if cand_indices.is_empty() {
            &dummy_cands[..]
        } else {
            cand_indices
        };
        let cand_srv = upload_slice(
            &self.device,
            &self.context,
            &mut self.cand_indices_buf,
            cand_slice,
        )?;

        let total_patch_u32 = patch_jobs.len() * FACE_ROI_PIXELS;
        let (patches_srv, patches_uav) = {
            let pb = ensure_rw_buf(&self.device, &mut self.patches_buf, total_patch_u32, 4)?;
            (pb.srv.clone(), pb.uav.clone())
        };
        let (sums_buf, sums_uav) = {
            let sb = ensure_rw_buf(&self.device, &mut self.sums_buf, total_sums, 4)?;
            (sb.buf.clone(), sb.uav.clone())
        };

        // SAFETY: all views belong to `self.device`, buffer sizes cover the dispatched ranges,
        // and UAVs/SRVs are unbound between passes to prevent D3D11 resource hazards.
        unsafe {
            // Pass 1: Extract Triangle-filtered ROI patches.
            self.context.CSSetShader(&self.extract_cs, None);
            let srvs1 = [Some(frame_srv.clone()), Some(pjobs_srv)];
            self.context.CSSetShaderResources(0, Some(&srvs1));
            let uavs1 = [Some(patches_uav)];
            self.context
                .CSSetUnorderedAccessViews(0, 1, Some(uavs1.as_ptr()), None);
            self.context.Dispatch(patch_jobs.len() as u32, 1, 1);

            let empty_uav: [Option<ID3D11UnorderedAccessView>; 1] = [None];
            let empty_srv4: [Option<ID3D11ShaderResourceView>; 4] = [None, None, None, None];
            self.context
                .CSSetUnorderedAccessViews(0, 1, Some(empty_uav.as_ptr()), None);
            self.context.CSSetShaderResources(0, Some(&empty_srv4));

            // Pass 2: Match patches against student templates in batch.
            self.context.CSSetShader(&self.match_cs, None);
            let srvs2 = [
                Some(patches_srv),
                Some(self.templates_srv.clone()),
                Some(mjobs_srv),
                Some(cand_srv),
            ];
            self.context.CSSetShaderResources(0, Some(&srvs2));
            let uavs2 = [Some(sums_uav)];
            self.context
                .CSSetUnorderedAccessViews(0, 1, Some(uavs2.as_ptr()), None);
            self.context
                .Dispatch(max_students.div_ceil(64), match_jobs.len() as u32, 1);

            self.context
                .CSSetUnorderedAccessViews(0, 1, Some(empty_uav.as_ptr()), None);
            self.context.CSSetShaderResources(0, Some(&empty_srv4));
        }

        let out = readback_u32(
            &self.device,
            &self.context,
            &sums_buf,
            &mut self.sums_staging,
            total_sums,
        )?;
        if !out.is_empty() {
            self.readback_syncs.fetch_add(1, Ordering::Relaxed);
        }
        Ok(out)
    }
}

/// Resolves anchored measured-screen `areas` into inclusive pixel rectangles `(x0, y0, w, h)`
/// on a frame of `frame_size`. Returns the full frame rectangle when `areas` is empty, exceeds
/// `MAX_DIFF_RECTS`, or cannot be mapped cleanly inside `frame_size`.
pub(crate) fn resolve_diff_rects_at(
    frame_size: (u32, u32),
    areas: &[(Area, Anchor)],
) -> Vec<(u32, u32, u32, u32)> {
    let full = || vec![(0, 0, frame_size.0, frame_size.1)];
    if areas.is_empty() || areas.len() > MAX_DIFF_RECTS || frame_size.0 == 0 || frame_size.1 == 0 {
        return full();
    }
    let Some(sc) = screen_scale(frame_size.0, frame_size.1) else {
        return full();
    };
    let mut rects = Vec::with_capacity(areas.len());
    for &((left, top, right, bottom), anchor) in areas {
        let (x0, y0) = spot_at(frame_size, sc, (left, top), anchor);
        let (x1, y1) = spot_at(frame_size, sc, (right, bottom), anchor);
        let (x0, y0, x1, y1) = (x0.floor(), y0.floor(), x1.ceil(), y1.ceil());
        let inside = x0 >= 0.0
            && y0 >= 0.0
            && x1 <= frame_size.0 as f32
            && y1 <= frame_size.1 as f32
            && x1 > x0
            && y1 > y0;
        if !inside {
            return full();
        }
        rects.push((x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32));
    }
    rects
}

#[cfg(test)]
pub(crate) fn resolve_diff_rects(
    frame_size: (u32, u32),
    areas: &[Area],
) -> Vec<(u32, u32, u32, u32)> {
    let anchored: Vec<(Area, Anchor)> = areas.iter().map(|&a| (a, Anchor::Middle)).collect();
    resolve_diff_rects_at(frame_size, &anchored)
}

fn push_patch_jobs(
    out: &mut Vec<PatchJob>,
    frame_size: (u32, u32),
    scale: f32,
    query: &FaceQuery,
    rows: std::ops::Range<u32>,
    places: &Places,
) -> bool {
    for &size in places.sizes {
        let half = query.side * size / 2.0;
        for &down in places.off {
            for &across in places.off {
                let (cx, cy) = (query.middle.0 + across, query.middle.1 + down);
                let (x0, y0) = spot(frame_size, scale, (cx - half, cy - half));
                let (x1, y1) = spot(frame_size, scale, (cx + half, cy + half));
                let (x0, y0, x1, y1) = (x0.round(), y0.round(), x1.round(), y1.round());
                let inside = x0 >= 0.0
                    && y0 >= 0.0
                    && x1 <= frame_size.0 as f32
                    && y1 <= frame_size.1 as f32
                    && x1 > x0
                    && y1 > y0;
                if !inside {
                    return false;
                }
                let out_base = (out.len() * FACE_ROI_PIXELS) as u32;
                out.push(PatchJob {
                    x0: x0 as u32,
                    y0: y0 as u32,
                    sw: (x1 - x0) as u32,
                    sh: (y1 - y0) as u32,
                    r0: rows.start,
                    r1: rows.end,
                    out_base,
                    pad: 0,
                });
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use image::{Rgb, RgbImage, imageops};

    use crate::{
        Squad,
        history::{FaceQuery, Reader, Sheet},
        standby::Sight,
    };

    #[test]
    fn gpu_diff_skips_static_frames_and_detects_single_pixel_change() {
        let reader = Reader::new();
        let Ok(mut gpu) = reader.gpu() else {
            return;
        };
        let mut frame = RgbImage::from_pixel(320, 180, Rgb([40, 80, 120]));
        assert!(gpu.ingest_rgb(&frame).unwrap(), "first frame is changed");
        assert!(
            !gpu.ingest_rgb(&frame).unwrap(),
            "identical frame is skipped on GPU"
        );
        assert!(
            !gpu.diff_resident_frames().unwrap(),
            "resident self-diff is unchanged"
        );

        frame.put_pixel(160, 90, Rgb([41, 80, 120]));
        assert!(
            gpu.ingest_rgb(&frame).unwrap(),
            "single-pixel change is detected"
        );
        assert!(
            !gpu.ingest_rgb(&frame).unwrap(),
            "subsequent identical frame is skipped again"
        );

        let readback = gpu.readback_full_rgb().unwrap().expect("resident frame");
        assert_eq!(readback, frame, "on-demand RGB readback is bit-exact");
        let (w, h, rgba) = gpu.readback_full_rgba().unwrap().expect("resident rgba");
        assert_eq!((w, h), (320, 180));
        assert_eq!(rgba.len(), 320 * 180 * 4);
        assert_eq!(
            &rgba[(90 * 320 + 160) * 4..(90 * 320 + 160) * 4 + 3],
            [41, 80, 120]
        );

        let (upload_b, staging_b) = gpu.retained_cpu_bytes();
        assert_eq!(upload_b, 0, "ingest_rgb does not retain upload_rgba buffer");
        assert!(
            staging_b <= super::MAX_PERSISTENT_STAGING_BYTES,
            "staging texture stays within persistent cap: {staging_b}"
        );

        gpu.clear_frame();
        assert_eq!(gpu.retained_cpu_bytes(), (0, 0));
        assert!(gpu.readback_full_rgb().unwrap().is_none());
    }

    #[test]
    fn full_screen_readback_does_not_retain_full_screen_staging_texture() {
        let reader = Reader::new();
        let Ok(mut gpu) = reader.gpu() else {
            return;
        };
        let frame = RgbImage::from_pixel(2370, 1333, Rgb([10, 20, 30]));
        gpu.ingest_rgb(&frame).unwrap();
        let _ = gpu.readback_full_rgb().unwrap().expect("full readback");
        let (upload_b, staging_b) = gpu.retained_cpu_bytes();
        assert_eq!(
            upload_b, 0,
            "no retained upload_rgba after 2370x1333 ingest"
        );
        assert_eq!(
            staging_b, 0,
            "full-screen 12.6 MB staging texture is temporary and released immediately"
        );
        gpu.trim_scratch();
        assert_eq!(gpu.retained_cpu_bytes(), (0, 0));
    }

    #[test]
    fn gpu_and_cpu_face_matching_agree_on_icons_and_empty_slots() {
        let reader = Reader::new();
        let Ok(mut gpu) = reader.gpu() else {
            return;
        };
        // Compose a 2370x1333 canvas with one striker icon, one special icon, and an empty slot.
        let mut frame = RgbImage::from_pixel(2370, 1333, Rgb([235, 240, 245]));
        let place_icon = |canvas: &mut RgbImage, student: i64, cx: u32, cy: u32, side: u32| {
            let icon = image::load_from_memory(crate::icon(student).unwrap())
                .unwrap()
                .to_rgba8();
            let resized = imageops::resize(&icon, side, side, imageops::FilterType::Triangle);
            let x0 = cx - side / 2;
            let y0 = cy - side / 2;
            for y in 0..side {
                for x in 0..side {
                    let [r, g, b, a] = resized.get_pixel(x, y).0;
                    if a >= 250 {
                        canvas.put_pixel(x0 + x, y0 + y, Rgb([r, g, b]));
                    }
                }
            }
        };
        place_icon(&mut frame, 10005, 500, 500, 100);
        place_icon(&mut frame, 20016, 800, 500, 100);

        let queries = [
            FaceQuery {
                middle: (500.0, 500.0),
                side: 100.0,
                rows: 0..24,
                squad: Squad::Main,
            },
            FaceQuery {
                middle: (800.0, 500.0),
                side: 100.0,
                rows: 0..24,
                squad: Squad::Support,
            },
            FaceQuery {
                middle: (1100.0, 500.0),
                side: 100.0,
                rows: 0..24,
                squad: Squad::Main,
            },
        ];
        let sheet = Sheet::of(&frame).expect("valid screen");
        let cpu = reader.faces_cpu(&sheet, &queries);
        gpu.ingest_rgb(&frame).unwrap();
        let gpu_res = reader.faces_gpu(&mut gpu, &queries).expect("gpu match");
        assert_eq!(cpu, vec![Some(10005), Some(20016), None]);
        assert_eq!(gpu_res, cpu);
    }

    #[test]
    fn gpu_matches_cpu_across_all_local_screen_fixtures() {
        let reader = Reader::new();
        let Ok(mut gpu) = reader.gpu() else {
            return;
        };
        let load = |name: &str| -> Option<RgbImage> {
            let path = format!("tests/fixtures/{name}.png");
            Path::new(&path)
                .exists()
                .then(|| image::open(path).unwrap().to_rgb8())
        };
        for name in [
            "history",
            "anonymous",
            "defended",
            "lost",
            "attacked",
            "off-cut",
        ] {
            if let Some(frame) = load(name) {
                gpu.ingest_rgb(&frame).unwrap();
                let (titled, gpu_battle) = reader.read_gpu(&mut gpu);
                assert!(titled, "{name} titled on GPU");
                assert_eq!(gpu_battle, reader.read(&frame), "{name} GPU == CPU");
            }
        }
        if let Some(frame) = load("list") {
            gpu.ingest_rgb(&frame).unwrap();
            assert_eq!(reader.list_gpu(&mut gpu), reader.list(&frame));
            let mut standing_gpu = crate::watch::Standing::default();
            let mut standing_cpu = crate::watch::Standing::default();
            let listing_tops = [398.0, 573.0, 747.0, 922.0];
            let syncs_before = gpu.readback_sync_count();
            let gpu_screen =
                crate::watch::inspect_gpu(&reader, &mut standing_gpu, &mut gpu, &listing_tops);
            let syncs_used = gpu.readback_sync_count() - syncs_before;
            let cpu_screen =
                crate::watch::inspect_cpu(&reader, &mut standing_cpu, &frame, &listing_tops);
            assert_eq!(gpu_screen, cpu_screen, "inspect_gpu == inspect_cpu on list");
            assert!(
                syncs_used <= 2,
                "inspect_gpu on list must use <= 2 GPU syncs, used {syncs_used}"
            );
        }
        for name in ["list-scrolled", "list-pressed"] {
            if let Some(frame) = load(name) {
                gpu.ingest_rgb(&frame).unwrap();
                let mut standing_gpu = crate::watch::Standing::default();
                let mut standing_cpu = crate::watch::Standing::default();
                let listing_tops = [398.0, 551.0, 573.0, 726.0, 747.0];
                let syncs_before = gpu.readback_sync_count();
                let gpu_screen =
                    crate::watch::inspect_gpu(&reader, &mut standing_gpu, &mut gpu, &listing_tops);
                let syncs_used = gpu.readback_sync_count() - syncs_before;
                let cpu_screen =
                    crate::watch::inspect_cpu(&reader, &mut standing_cpu, &frame, &listing_tops);
                assert_eq!(
                    gpu_screen, cpu_screen,
                    "inspect_gpu == inspect_cpu on {name}"
                );
                assert!(
                    syncs_used <= 2,
                    "inspect_gpu on {name} must use <= 2 GPU syncs, used {syncs_used}"
                );
            }
        }
        if let Some(frame) = load("opponent") {
            gpu.ingest_rgb(&frame).unwrap();
            assert_eq!(reader.front_gpu(&mut gpu), reader.front(&frame));
            assert_eq!(
                crate::opponent::name_gpu(&mut gpu),
                crate::opponent::name(&frame)
            );
        }
        if let Some(frame) = load("formation") {
            gpu.ingest_rgb(&frame).unwrap();
            assert_eq!(reader.formation_gpu(&mut gpu), reader.formation(&frame));
        }
        if let Some(frame) = load("standby") {
            gpu.ingest_rgb(&frame).unwrap();
            let mut sight = Sight::default();
            let gpu_team = sight.read_gpu(&reader, &mut gpu).map(|(t, _)| t);
            assert_eq!(gpu_team, reader.standby(&frame));
        }
    }

    #[test]
    fn gpu_engine_enables_d3d11_multithread_protection() {
        use windows::{Win32::Graphics::Direct3D11::ID3D11Multithread, core::Interface};

        let reader = Reader::new();
        let Ok(gpu) = reader.gpu() else {
            return;
        };
        let mt = gpu
            .context
            .cast::<ID3D11Multithread>()
            .expect("ID3D11DeviceContext supports ID3D11Multithread");
        // SAFETY: `mt` is a valid COM interface queried from `gpu.context`.
        let protected = unsafe { mt.GetMultithreadProtected() }.as_bool();
        assert!(protected, "D3D11 multithread protection must be enabled");
    }

    #[test]
    fn async_incoming_pipeline_recycles_textures_and_serves_mcp_snapshots() {
        let reader = Reader::new();
        let Ok(mut gpu) = reader.gpu() else {
            return;
        };
        let latest = crate::capture::LatestFrame::new();
        let mut img_a = RgbImage::from_pixel(320, 180, Rgb([20, 40, 60]));
        let img_b = {
            let mut b = img_a.clone();
            b.put_pixel(10, 10, Rgb([25, 40, 60]));
            b
        };

        let upload = |tex: &mut super::GpuTex, img: &RgbImage| {
            let mut rgba = vec![255u8; (img.width() * img.height() * 4) as usize];
            for (dst, src) in rgba
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(img.as_raw().as_chunks::<3>().0)
            {
                dst[0] = src[0];
                dst[1] = src[1];
                dst[2] = src[2];
            }
            // SAFETY: `rgba` matches `tex` RGBA8 dimensions.
            unsafe {
                tex.context.UpdateSubresource(
                    &tex.tex,
                    0,
                    None,
                    rgba.as_ptr().cast(),
                    img.width() * 4,
                    0,
                );
            }
        };

        // Frame 1 (A): WGC acquires write slot, copies, publishes to LatestFrame.
        let mut slot1 = latest
            .acquire_write_slot(&gpu.device, &gpu.context, 320, 180)
            .unwrap();
        upload(&mut slot1, &img_a);
        let arc1 = std::sync::Arc::new(slot1);
        latest.publish(std::sync::Arc::clone(&arc1));
        assert_eq!(latest.dimensions(), Some((320, 180)));
        assert_eq!(latest.snapshot_rgb().unwrap(), Some(img_a.clone()));

        // Watch accepts Frame 1 -> first frame is changed.
        let (changed1, prev1) = gpu.accept_incoming_in_areas(arc1, &[]).unwrap();
        assert!(changed1, "first incoming GPU frame is changed");
        assert!(prev1.is_none());

        // Frame 2 (identical A): watch diffs on watch thread -> unchanged, recycles prev.
        let mut slot2 = latest
            .acquire_write_slot(&gpu.device, &gpu.context, 320, 180)
            .unwrap();
        upload(&mut slot2, &img_a);
        let arc2 = std::sync::Arc::new(slot2);
        latest.publish(std::sync::Arc::clone(&arc2));
        let (changed2, prev2) = gpu.accept_incoming_in_areas(arc2, &[]).unwrap();
        assert!(!changed2, "identical incoming GPU frame skips recognition");
        latest.recycle(prev2.expect("previous texture returned for recycling"));

        // Frame 3 (changed B): reuses recycled slot, watch detects single-pixel change.
        let mut slot3 = latest
            .acquire_write_slot(&gpu.device, &gpu.context, 320, 180)
            .unwrap();
        upload(&mut slot3, &img_b);
        let arc3 = std::sync::Arc::new(slot3);
        latest.publish(std::sync::Arc::clone(&arc3));
        let (changed3, prev3) = gpu.accept_incoming_in_areas(arc3, &[]).unwrap();
        assert!(changed3, "modified incoming GPU frame detected");
        latest.recycle(prev3.expect("previous texture returned for recycling"));
        assert_eq!(latest.snapshot_rgb().unwrap(), Some(img_b));

        // Window close clears both LatestFrame and watch GpuEngine; reopen starts fresh.
        latest.clear();
        gpu.clear_frame();
        assert_eq!(latest.dimensions(), None);
        assert_eq!(latest.snapshot_rgb().unwrap(), None);

        img_a.put_pixel(0, 0, Rgb([99, 88, 77]));
        let mut slot4 = latest
            .acquire_write_slot(&gpu.device, &gpu.context, 320, 180)
            .unwrap();
        upload(&mut slot4, &img_a);
        let arc4 = std::sync::Arc::new(slot4);
        latest.publish(std::sync::Arc::clone(&arc4));
        let (changed4, _) = gpu.accept_incoming_in_areas(arc4, &[]).unwrap();
        assert!(
            changed4,
            "first frame after window reopen always triggers inspect"
        );
    }

    #[test]
    fn persistent_staging_replaces_without_exceeding_cap_across_large_rois() {
        let reader = Reader::new();
        let Ok(mut gpu) = reader.gpu() else {
            return;
        };
        let frame = RgbImage::from_pixel(2370, 1333, Rgb([10, 20, 30]));
        gpu.ingest_rgb(&frame).unwrap();
        let cap = gpu.persistent_staging_cap();
        // History damage columns batch (~1656 x 485 = 3.06 MiB) and list band (~1444 x 662 = 3.65 MiB)
        // both stay persistent and reuse a single 1656x662 staging texture (~4.18 MiB <= cap).
        let _ = gpu.read_roi_rgb((0, 0, 1656, 485)).unwrap();
        let _ = gpu.read_roi_rgb((463, 387, 1444, 662)).unwrap();
        let allocs_after_warm = gpu.staging_alloc_count();
        for _ in 0..4 {
            let _ = gpu.read_roi_rgb((0, 0, 1656, 485)).unwrap();
            let _ = gpu.read_roi_rgb((463, 387, 1444, 662)).unwrap();
        }
        assert_eq!(
            gpu.staging_alloc_count(),
            allocs_after_warm,
            "switching between history and list reuses persistent staging without reallocation"
        );
        assert_eq!(gpu.temp_staging_flush_count(), 0);

        // Two individually valid ROIs whose combined bounding box exceeds `cap` replace
        // the persistent staging texture instead of churning a temporary texture every frame.
        let _ = gpu.read_roi_rgb((0, 0, 2200, 500)).unwrap();
        let _ = gpu.read_roi_rgb((0, 0, 1000, 1200)).unwrap();
        let (_, staging_replaced) = gpu.retained_cpu_bytes();
        assert!(
            staging_replaced <= cap,
            "persistent staging must stay <= cap ({cap}): {staging_replaced}"
        );
        assert_eq!(
            staging_replaced,
            1000 * 1200 * 4,
            "persistent staging replaced with exact requested size for reuse"
        );
        assert_eq!(gpu.temp_staging_flush_count(), 0);
    }

    #[test]
    fn high_res_list_band_reuses_persistent_staging_without_flushes() {
        let reader = Reader::new();
        for (w, h) in [(2560u32, 1440u32), (3072, 1728), (3840, 2160)] {
            let Ok(mut gpu) = reader.gpu() else {
                return;
            };
            let frame = RgbImage::from_pixel(w, h, Rgb([10, 20, 30]));
            gpu.ingest_rgb(&frame).unwrap();
            let band = super::resolve_diff_rects((w, h), &[crate::list::BAND])[0];
            let titles: Vec<_> = [
                crate::history::TITLE,
                crate::list::TITLE,
                crate::opponent::TITLE,
                crate::standby::TITLE,
            ]
            .into_iter()
            .map(|a| gpu.area_rect(a, 0.0).unwrap())
            .collect();

            // Warmup frame: Phase 1 titles + Phase 2 list band.
            let _ = gpu.read_rois_rgb(&titles).unwrap();
            let _ = gpu.with_mapped_roi(band, |m| m.width()).unwrap();
            let allocs_after_first = gpu.staging_alloc_count();
            let flushes_after_first = gpu.temp_staging_flush_count();
            assert_eq!(
                flushes_after_first, 0,
                "{w}x{h} list band must not fall back to temporary staging flush"
            );

            // Subsequent frames must reuse persistent staging with zero allocations and zero flushes.
            for _ in 0..5 {
                let _ = gpu.read_rois_rgb(&titles).unwrap();
                let _ = gpu.with_mapped_roi(band, |m| m.height()).unwrap();
            }
            assert_eq!(
                gpu.staging_alloc_count(),
                allocs_after_first,
                "{w}x{h} must reuse persistent staging across frames without reallocation"
            );
            assert_eq!(
                gpu.temp_staging_flush_count(),
                0,
                "{w}x{h} must perform zero temporary staging flushes"
            );
            let (_, retained) = gpu.retained_cpu_bytes();
            assert!(
                retained >= band.2 as usize * band.3 as usize * 4,
                "{w}x{h} persistent staging must retain list band size: {retained}"
            );
        }
    }

    #[test]
    fn roi_diff_ignores_background_and_timer_changes_but_detects_modal_changes() {
        let reader = Reader::new();
        let Ok(mut gpu) = reader.gpu() else {
            return;
        };
        let list_areas = [
            (crate::list::TITLE, crate::history::Anchor::Middle),
            (crate::list::BAND, crate::history::Anchor::Middle),
        ];
        let base = RgbImage::from_pixel(2370, 1333, Rgb([30, 40, 50]));
        assert!(
            gpu.ingest_rgb_in_areas(&base, &list_areas).unwrap(),
            "first frame always triggers diff"
        );

        // Mutate outer lobby background (top-left, right edge) and header countdown area
        // outside `list::TITLE` and above `list::BAND`.
        let mut bg_changed = base.clone();
        bg_changed.put_pixel(10, 10, Rgb([250, 10, 10]));
        bg_changed.put_pixel(2300, 1200, Rgb([10, 250, 10]));
        // Countdown timer region right of list::TITLE (x=1500, y=320) and above SIGHT.0 (y=387).
        bg_changed.put_pixel(1500, 320, Rgb([255, 255, 255]));
        assert!(
            !gpu.ingest_rgb_in_areas(&bg_changed, &list_areas).unwrap(),
            "background animation and countdown outside modal ROIs must produce diff_changed == false"
        );

        // Mutate a pixel inside `list::BAND` (row content / scroll / dimming).
        let mut band_changed = bg_changed.clone();
        band_changed.put_pixel(1000, 600, Rgb([200, 200, 200]));
        assert!(
            gpu.ingest_rgb_in_areas(&band_changed, &list_areas).unwrap(),
            "change inside list band must produce diff_changed == true"
        );
        assert!(
            !gpu.ingest_rgb_in_areas(&band_changed, &list_areas).unwrap(),
            "static frame after band change skips again"
        );

        // Mutate a pixel inside `list::TITLE` (modal closed / replaced by another dialog).
        let mut title_changed = band_changed.clone();
        title_changed.put_pixel(1150, 320, Rgb([255, 0, 0]));
        assert!(
            gpu.ingest_rgb_in_areas(&title_changed, &list_areas)
                .unwrap(),
            "change inside list title must produce diff_changed == true"
        );
    }

    #[test]
    fn gpu_engine_reports_dxgi_adapter_name() {
        let reader = Reader::new();
        let Ok(gpu) = reader.gpu() else {
            return;
        };
        let name = gpu.adapter_name().expect("hardware D3D11 adapter name");
        assert!(!name.trim().is_empty(), "adapter name must be non-empty");
    }

    #[test]
    fn concurrent_copy_and_nonblocking_map_share_immediate_context_safely() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let reader = Reader::new();
        let Ok(mut gpu) = reader.gpu() else {
            return;
        };
        let latest = crate::capture::LatestFrame::new();
        let frame = RgbImage::from_pixel(1280, 720, Rgb([20, 30, 40]));
        gpu.ingest_rgb(&frame).unwrap();

        let src_tex = super::GpuTex::new(gpu.device.clone(), gpu.context.clone(), 1280, 720)
            .expect("source tex");
        let dev = gpu.device.clone();
        let ctx = gpu.context.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let latest_bg = latest.clone();

        // Background producer mimics 60fps WGC `CopySubresourceRegion` on the shared context.
        let producer = std::thread::spawn(move || {
            let mut copies = 0u32;
            while !stop_bg.load(Ordering::Relaxed) {
                if let Ok(mut dst) = latest_bg.acquire_write_slot(&dev, &ctx, 1280, 720) {
                    dst.copy_from(&src_tex.tex, (0, 0, 1280, 720));
                    latest_bg.publish(Arc::new(dst));
                    copies += 1;
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            copies
        });

        for _ in 0..40 {
            let _ = gpu.diff_resident_frames().unwrap();
            let _ = gpu
                .with_mapped_roi((100, 100, 640, 360), |m| m.rgb(0, 0))
                .unwrap();
        }
        stop.store(true, Ordering::Relaxed);
        let copies = producer.join().expect("producer thread");
        assert!(copies > 0, "producer executed concurrent copies cleanly");
    }
}
