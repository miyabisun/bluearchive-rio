//! Direct3D 11 compute engine for GPU-resident capture frames:
//! - Static-frame diff skip (`diff_cs`, < 0.2 ms at 2370x1333 with 4-byte readback)
//! - Batched Triangle-filtered face ROI extraction (`extract_patches_cs`)
//! - Batched L1 distance matrix against pre-uploaded student face templates (`match_faces_cs`)
//! - Small ROI CPU readback and on-demand full-frame readback for MCP screenshots.

use std::{ffi::c_void, mem::size_of, ptr};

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
                D3D11_MAP_READ, D3D11_MAP_WRITE_DISCARD, D3D11_MAPPED_SUBRESOURCE,
                D3D11_RESOURCE_MISC_BUFFER_STRUCTURED, D3D11_SDK_VERSION,
                D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
                D3D11_UAV_DIMENSION_BUFFER, D3D11_UNORDERED_ACCESS_VIEW_DESC, D3D11_USAGE_DEFAULT,
                D3D11_USAGE_DYNAMIC, D3D11_USAGE_IMMUTABLE, D3D11_USAGE_STAGING, D3D11CreateDevice,
                ID3D11Buffer, ID3D11ComputeShader, ID3D11Device, ID3D11DeviceContext,
                ID3D11Multithread, ID3D11ShaderResourceView, ID3D11Texture2D,
                ID3D11UnorderedAccessView,
            },
            Dxgi::{
                Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC},
                IDXGIDevice3,
            },
        },
    },
    core::{Interface, PCSTR},
};

use crate::{
    Squad,
    history::{
        Area, FACE_FAR, FACE_NEAR, FACE_ROI_PIXELS, FACE_ROI_W, FACE_Y0, FACE_Y1, FARTHER,
        FaceQuery, NEAR_BY, Places, SquadBank, clear, scale as screen_scale, spot,
    },
};

const DIFF_HLSL: &str = r#"
Texture2D<unorm float4> currTex : register(t0);
Texture2D<unorm float4> prevTex : register(t1);
RWStructuredBuffer<uint> diffOut : register(u0);

cbuffer DiffParams : register(b0) {
    uint width;
    uint height;
    uint pad0;
    uint pad1;
};

groupshared uint s_diff;

[numthreads(16, 16, 1)]
void main(uint3 dtid : SV_DispatchThreadID, uint gidx : SV_GroupIndex) {
    if (gidx == 0) {
        s_diff = 0;
    }
    GroupMemoryBarrierWithGroupSync();

    if (dtid.x < width && dtid.y < height) {
        float3 c = currTex.Load(int3(dtid.xy, 0)).rgb;
        float3 p = prevTex.Load(int3(dtid.xy, 0)).rgb;
        uint3 cu = uint3(round(c * 255.0));
        uint3 pu = uint3(round(p * 255.0));
        if (any(cu != pu)) {
            InterlockedOr(s_diff, 1u);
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

#[repr(C)]
#[derive(Clone, Copy)]
struct DiffParams {
    width: u32,
    height: u32,
    pad0: u32,
    pad1: u32,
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

struct FramePair {
    width: u32,
    height: u32,
    tex: [ID3D11Texture2D; 2],
    srv: [ID3D11ShaderResourceView; 2],
    /// Index of the most recently accepted resident frame.
    latest: usize,
    has_latest: bool,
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

/// Maximum byte size of the persistent ROI staging texture (`4 MiB`). Covers active
/// 60fps ROI batches (history damage columns ~3.2 MiB, list scroll band ~3.1 MiB) while
/// forcing full-screen readbacks (~12.6 MiB) to use a temporary staging texture that is
/// released immediately after mapping.
const MAX_PERSISTENT_STAGING_BYTES: usize = 4 * 1024 * 1024;

/// Hardware Direct3D 11 compute engine for GPU-resident frame diffing, batched face
/// recognition, ROI readback, and on-demand full-frame screenshots.
pub struct GpuEngine {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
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
    frames: Option<FramePair>,
    staging: Option<StagingTex>,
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
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        context
            .Map(&staging.buf, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .map_err(|e| format!("Map(readback) failed: {e}"))?;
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
        if let Ok(multithread) = context.cast::<ID3D11Multithread>() {
            // SAFETY: `multithread` is a valid COM interface queried from `context`.
            // The return value is the previous protection state, which we do not need.
            unsafe {
                let _ = multithread.SetMultithreadProtected(true);
            }
        }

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

        Ok(Self {
            device,
            context,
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
            frames: None,
            staging: None,
        })
    }

    /// Flushes deferred D3D11 destructions and asks DXGI to trim driver-retained scratch
    /// memory (internal upload/staging pools) so Private Bytes stay minimal.
    pub fn trim(&self) {
        // SAFETY: immediate context and DXGI device belong to `self.device`.
        unsafe {
            self.context.Flush();
            if let Ok(dxgi) = self.device.cast::<IDXGIDevice3>() {
                dxgi.Trim();
            }
        }
    }

    /// Returns whether this engine shares the same underlying D3D11 device as `other`.
    pub(crate) fn same_device(&self, other: &ID3D11Device) -> bool {
        &self.device == other
    }

    /// Current GPU-resident frame dimensions, if any frame has been ingested.
    pub(crate) fn frame_dimensions(&self) -> Option<(u32, u32)> {
        self.frames
            .as_ref()
            .filter(|f| f.has_latest)
            .map(|f| (f.width, f.height))
    }

    /// Releases transient staging and compute scratch buffers and trims DXGI driver pools
    /// while keeping the resident frame pair intact (e.g. when paused or idle).
    pub fn trim_scratch(&mut self) {
        self.staging = None;
        self.patches_buf = None;
        self.sums_buf = None;
        self.sums_staging = None;
        self.trim();
    }

    /// Releases resident frames, staging textures, and transient scratch buffers (e.g. when
    /// the game window closes).
    pub(crate) fn clear_frame(&mut self) {
        self.frames = None;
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

    fn ensure_frames(&mut self, width: u32, height: u32) -> Result<&mut FramePair, String> {
        let recreate = self
            .frames
            .as_ref()
            .is_none_or(|f| f.width != width || f.height != height);
        if recreate {
            let had_old = self.frames.take().is_some();
            if had_old {
                self.trim();
            }
            let (tex0, srv0) = create_frame_tex(&self.device, width, height)?;
            let (tex1, srv1) = create_frame_tex(&self.device, width, height)?;
            self.frames = Some(FramePair {
                width,
                height,
                tex: [tex0, tex1],
                srv: [srv0, srv1],
                latest: 0,
                has_latest: false,
            });
        }
        Ok(self.frames.as_mut().expect("allocated above"))
    }

    /// Copies the client sub-rectangle `(left, top, width, height)` of a live capture
    /// `ID3D11Texture2D` into VRAM and checks for pixel changes against the previous frame
    /// entirely on the GPU. Returns `Ok(true)` when the frame changed (or is the first frame)
    /// and `Ok(false)` when identical to the previous frame.
    pub(crate) fn ingest_texture(
        &mut self,
        src: &ID3D11Texture2D,
        (left, top, width, height): (u32, u32, u32, u32),
    ) -> Result<bool, String> {
        if width == 0 || height == 0 {
            return Ok(false);
        }
        self.ensure_frames(width, height)?;
        let (target_idx, prev_idx, had_prev) = {
            let f = self.frames.as_ref().expect("exists");
            if f.has_latest {
                (1 - f.latest, f.latest, true)
            } else {
                (0, 0, false)
            }
        };

        let src_box = D3D11_BOX {
            left,
            top,
            front: 0,
            right: left + width,
            bottom: top + height,
            back: 1,
        };
        {
            let f = self.frames.as_ref().expect("exists");
            // SAFETY: valid D3D11 textures on the same device and verified crop box.
            unsafe {
                self.context.CopySubresourceRegion(
                    &f.tex[target_idx],
                    0,
                    0,
                    0,
                    0,
                    src,
                    0,
                    Some(&src_box),
                );
            }
        }

        if !had_prev {
            let f = self.frames.as_mut().expect("exists");
            f.latest = target_idx;
            f.has_latest = true;
            return Ok(true);
        }

        let changed = self.dispatch_diff(target_idx, prev_idx, width, height)?;
        if changed {
            let f = self.frames.as_mut().expect("exists");
            f.latest = target_idx;
        }
        Ok(changed)
    }

    /// Uploads a CPU `RgbImage` into the resident GPU texture and runs GPU diff against
    /// the previous resident frame. Returns `Ok(true)` if changed or first frame.
    pub fn ingest_rgb(&mut self, frame: &RgbImage) -> Result<bool, String> {
        let (width, height) = frame.dimensions();
        if width == 0 || height == 0 {
            return Ok(false);
        }
        self.ensure_frames(width, height)?;
        let (target_idx, prev_idx, had_prev) = {
            let f = self.frames.as_ref().expect("exists");
            if f.has_latest {
                (1 - f.latest, f.latest, true)
            } else {
                (0, 0, false)
            }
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
        {
            let f = self.frames.as_ref().expect("exists");
            // SAFETY: `upload_rgba` holds `width * height * 4` RGBA8 bytes matching `tex`.
            unsafe {
                self.context.UpdateSubresource(
                    &f.tex[target_idx],
                    0,
                    None,
                    upload_rgba.as_ptr().cast(),
                    width * 4,
                    0,
                );
            }
        }
        drop(upload_rgba);

        if !had_prev {
            let f = self.frames.as_mut().expect("exists");
            f.latest = target_idx;
            f.has_latest = true;
            return Ok(true);
        }

        let changed = self.dispatch_diff(target_idx, prev_idx, width, height)?;
        if changed {
            let f = self.frames.as_mut().expect("exists");
            f.latest = target_idx;
        }
        Ok(changed)
    }

    /// Runs only the GPU diff shader between the two resident frame slots without re-uploading.
    /// Useful for benchmarking pure GPU-resident static-frame diff latency.
    pub fn diff_resident_frames(&self) -> Result<bool, String> {
        let f = self
            .frames
            .as_ref()
            .filter(|f| f.has_latest)
            .ok_or_else(|| "no resident frame".to_owned())?;
        self.dispatch_diff(f.latest, f.latest, f.width, f.height)
    }

    fn dispatch_diff(
        &self,
        curr_idx: usize,
        prev_idx: usize,
        width: u32,
        height: u32,
    ) -> Result<bool, String> {
        let f = self.frames.as_ref().expect("frames exist");
        let params = DiffParams {
            width,
            height,
            pad0: 0,
            pad1: 0,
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
            let srvs = [Some(f.srv[curr_idx].clone()), Some(f.srv[prev_idx].clone())];
            self.context.CSSetShaderResources(0, Some(&srvs));
            let uavs = [Some(self.diff_out.uav.clone())];
            self.context
                .CSSetUnorderedAccessViews(0, 1, Some(uavs.as_ptr()), None);

            self.context
                .Dispatch(width.div_ceil(16), height.div_ceil(16), 1);

            let empty_uav: [Option<ID3D11UnorderedAccessView>; 1] = [None];
            let empty_srv: [Option<ID3D11ShaderResourceView>; 2] = [None, None];
            self.context
                .CSSetUnorderedAccessViews(0, 1, Some(empty_uav.as_ptr()), None);
            self.context.CSSetShaderResources(0, Some(&empty_srv));

            self.context
                .CopyResource(&self.diff_staging.buf, &self.diff_out.buf);
            let mut read = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(
                    &self.diff_staging.buf,
                    0,
                    D3D11_MAP_READ,
                    0,
                    Some(&mut read),
                )
                .map_err(|e| format!("Map(diff_staging) failed: {e}"))?;
            let flag = ptr::read(read.pData.cast::<u32>());
            self.context.Unmap(&self.diff_staging.buf, 0);
            flag
        };
        Ok(diff_flag != 0)
    }

    /// Acquires a staging texture of at least `width x height`. Small ROIs (<= 1 MiB) reuse
    /// a persistent staging texture; larger one-off readbacks return a temporary texture that
    /// is released as soon as the caller finishes mapping it.
    fn acquire_staging(
        &mut self,
        width: u32,
        height: u32,
    ) -> Result<(ID3D11Texture2D, bool), String> {
        let bytes = width as usize * height as usize * 4;
        if bytes > MAX_PERSISTENT_STAGING_BYTES {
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
            if combined_bytes > MAX_PERSISTENT_STAGING_BYTES {
                return Ok((create_staging_tex(&self.device, width, height)?, true));
            }
            let tex = create_staging_tex(&self.device, new_w, new_h)?;
            self.staging = Some(StagingTex {
                width: new_w,
                height: new_h,
                tex,
            });
        }
        Ok((
            self.staging.as_ref().expect("allocated above").tex.clone(),
            false,
        ))
    }

    /// Reads back a sub-rectangle `(left, top, width, height)` of the latest GPU-resident
    /// frame into an `RgbImage` without copying the full screen.
    pub(crate) fn read_roi_rgb(
        &mut self,
        (left, top, width, height): (u32, u32, u32, u32),
    ) -> Result<RgbImage, String> {
        let (frame_tex, fw, fh) = {
            let f = self
                .frames
                .as_ref()
                .filter(|f| f.has_latest)
                .ok_or_else(|| "no resident frame".to_owned())?;
            (f.tex[f.latest].clone(), f.width, f.height)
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
        let mut rgb = Vec::with_capacity((width as usize) * (height as usize) * 3);
        // SAFETY: `staging` is at least `width x height` RGBA8 with `D3D11_CPU_ACCESS_READ`.
        unsafe {
            self.context
                .CopySubresourceRegion(&staging, 0, 0, 0, 0, &frame_tex, 0, Some(&src_box));
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| format!("Map(roi staging) failed: {e}"))?;
            let pitch = mapped.RowPitch as usize;
            let base = mapped.pData.cast::<u8>();
            for y in 0..height as usize {
                let row = std::slice::from_raw_parts(base.add(y * pitch), width as usize * 4);
                for px in row.as_chunks::<4>().0 {
                    rgb.extend_from_slice(&px[..3]);
                }
            }
            self.context.Unmap(&staging, 0);
        }
        drop(staging);
        if temporary {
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
                .frames
                .as_ref()
                .filter(|f| f.has_latest)
                .ok_or_else(|| "no resident frame".to_owned())?;
            (f.tex[f.latest].clone(), f.width, f.height)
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
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| format!("Map(batch roi staging) failed: {e}"))?;
            let pitch = mapped.RowPitch as usize;
            let base = mapped.pData.cast::<u8>();
            for &(dx, dy, w, h) in &placements {
                let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
                for y in 0..h as usize {
                    let row = std::slice::from_raw_parts(
                        base.add((dy as usize + y) * pitch + dx as usize * 4),
                        w as usize * 4,
                    );
                    for px in row.as_chunks::<4>().0 {
                        rgb.extend_from_slice(&px[..3]);
                    }
                }
                out.push(
                    RgbImage::from_raw(w, h, rgb)
                        .ok_or_else(|| "ROI buffer size mismatch".to_owned())?,
                );
            }
            self.context.Unmap(&staging, 0);
        }
        drop(staging);
        if temporary {
            // SAFETY: flushing allows D3D11 to reclaim the dropped staging texture immediately.
            unsafe { self.context.Flush() };
        }
        Ok(out)
    }

    /// Resolves a measured-screen `area` (shifted horizontally by `shift`) into pixel bounds.
    pub(crate) fn area_rect(&self, area: Area, shift: f32) -> Option<(u32, u32, u32, u32)> {
        let size = self.frame_dimensions()?;
        let sc = screen_scale(size.0, size.1)?;
        let (x0, y0) = spot(size, sc, (area.0 + shift, area.1));
        let (x1, y1) = spot(size, sc, (area.2 + shift, area.3));
        let (x0, y0, x1, y1) = (x0.round(), y0.round(), x1.round(), y1.round());
        let inside = x0 >= 0.0
            && y0 >= 0.0
            && x1 <= size.0 as f32
            && y1 <= size.1 as f32
            && x1 > x0
            && y1 > y0;
        inside.then_some((x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32))
    }

    /// Reads back multiple measured-screen areas in one GPU sync.
    pub(crate) fn crop_areas(&mut self, areas: &[(Area, f32)]) -> Option<Vec<RgbImage>> {
        let mut rects = Vec::with_capacity(areas.len());
        for &(area, shift) in areas {
            rects.push(self.area_rect(area, shift)?);
        }
        self.read_rois_rgb(&rects).ok()
    }

    /// Reads back a measured-screen `area` (shifted by `shift` horizontally) from the latest
    /// GPU-resident frame as an `RgbImage`.
    pub(crate) fn crop_area(&mut self, area: Area, shift: f32) -> Option<RgbImage> {
        let rect = self.area_rect(area, shift)?;
        self.read_roi_rgb(rect).ok()
    }

    /// Reads back the entire latest GPU-resident frame as an `RgbImage` on demand
    /// (for MCP screenshot capture). Returns `Ok(None)` when no frame is resident.
    pub fn readback_full_rgb(&mut self) -> Result<Option<RgbImage>, String> {
        let Some((w, h)) = self.frame_dimensions() else {
            return Ok(None);
        };
        self.read_roi_rgb((0, 0, w, h)).map(Some)
    }

    /// Reads back the entire latest GPU-resident frame as tightly packed RGBA8 bytes + `(w, h)`
    /// on demand (for PNG/JPEG encoding in MCP tools).
    pub(crate) fn readback_full_rgba(&mut self) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
        let Some((w, h)) = self.frame_dimensions() else {
            return Ok(None);
        };
        let frame_tex = {
            let f = self.frames.as_ref().expect("has_latest");
            f.tex[f.latest].clone()
        };
        let staging = create_staging_tex(&self.device, w, h)?;
        let src_box = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: w,
            bottom: h,
            back: 1,
        };
        let row_bytes = w as usize * 4;
        let mut rgba = vec![0u8; row_bytes * h as usize];
        // SAFETY: `staging` is `w x h` RGBA8 with `D3D11_CPU_ACCESS_READ`.
        unsafe {
            self.context
                .CopySubresourceRegion(&staging, 0, 0, 0, 0, &frame_tex, 0, Some(&src_box));
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| format!("Map(full staging) failed: {e}"))?;
            let pitch = mapped.RowPitch as usize;
            let base = mapped.pData.cast::<u8>();
            for y in 0..h as usize {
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
        Ok(Some((w, h, rgba)))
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
                .frames
                .as_ref()
                .filter(|f| f.has_latest)
                .ok_or_else(|| "no resident frame".to_owned())?;
            (f.srv[f.latest].clone(), (f.width, f.height))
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

        readback_u32(
            &self.device,
            &self.context,
            &sums_buf,
            &mut self.sums_staging,
            total_sums,
        )
    }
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
}
