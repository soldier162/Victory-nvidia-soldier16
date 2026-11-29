//! Presented planes as one image: the console's display shows each plane's
//! source rectangle scaled into its place on the screen, and puts the
//! second (the interface) over the first (the scene). The game presents two
//! planes on Series S; a title with a dynamic resolution presents part of
//! its texture (`D3D12XBOX_PRESENT_PLANE_PARAMETERS::pSrcViewRects`).

use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{PCSTR, s};

use crate::host::Host;

/// Display-space lift of dark scene pixels, before the interface is blended.
/// Zero preserves the title's output; the largest accepted lift is 0.3.
pub(crate) fn shadow_lift() -> f32 {
    std::env::var("VICTORY_SHADOW_LIFT")
        .ok()
        .and_then(|s| s.parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
        .clamp(0.0, 0.3)
}

/// Where a plane is shown: its source rectangle (pixels of its texture,
/// left, top, right, bottom; `None`: all of it) and its place on the screen
/// (fractions of it, the same order; `None`: all of it), as
/// `pSrcViewRects` and `pDestPlacementBase` give them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Placement {
    pub source: Option<[i32; 4]>,
    pub dest: Option<[f32; 4]>,
}

impl Placement {
    pub const WHOLE: Placement = Placement { source: None, dest: None };

    /// The texture shown whole over the whole screen.
    pub(crate) fn is_whole(&self, width: u64, height: u32) -> bool {
        self.uv(width, height) == [0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0]
    }

    /// The shader's constants: the source as texture coordinates, then the
    /// place on the screen.
    pub(crate) fn uv(&self, width: u64, height: u32) -> [f32; 8] {
        let [w, h] = [width as f32, height as f32];
        let source = self.source.map_or([0.0, 0.0, 1.0, 1.0], |[l, t, r, b]| {
            [l as f32 / w, t as f32 / h, r as f32 / w, b as f32 / h]
        });
        let dest = self.dest.unwrap_or([0.0, 0.0, 1.0, 1.0]);
        [source[0], source[1], source[2], source[3], dest[0], dest[1], dest[2], dest[3]]
    }
}

/// Root constants: each plane's source and place (8 each), whether there
/// is a second plane, then the shadow lift ([`PLANE_CONSTANTS`]); then the
/// interface band and the HDR output's six.
const PLANE_CONSTANTS: u32 = 18;
const CONSTANTS: u32 = PLANE_CONSTANTS + 6;

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=24, b0, visibility=SHADER_VISIBILITY_PIXEL), DescriptorTable(SRV(t0, numDescriptors=2), visibility=SHADER_VISIBILITY_PIXEL), StaticSampler(s0, filter=FILTER_MIN_MAG_MIP_LINEAR, addressU=TEXTURE_ADDRESS_CLAMP, addressV=TEXTURE_ADDRESS_CLAMP)"
// The share of the screen width the interface may use (its aspect over the
// output's): 0 leaves both planes full-frame exactly as before; below 1 the
// interface is kept at its console aspect and the world keeps the bars.
// The rest is the HDR output (VICTORY_HDR). out_kind 0 keeps the original
// gamma-space blend (3: one plane alone onto a float chain, unclamped). 1 blends in linear light and writes PQ/Rec.2020, for the
// HDR10 swap chain. 2 blends the same way and writes gamma 2.2/Rec.709: the
// way down for a title that renders HDR when the swap chain is not HDR10.
// Spaces: 0 gamma 2.2 / Rec.709, 1 linear scRGB (1.0 = 80 nits), 2 PQ / Rec.2020,
// 3 linear Rec.709 with 1.0 = paper white (what an _SRGB view samples as).
// The curve, the two matrices and the knee are hdr.rs's; the tests under this
// file compare this text with the numbers there.
// The first 18 constants are each plane's source rectangle and place on
// the screen, whether there is a second plane and the shadow lift (from
// upstream); the six after them are the interface band and the HDR output.
cbuffer Planes : register(b0) {
    float4 scene_source; float4 scene_place;
    float4 over_source; float4 over_place;
    uint has_over; float shadow_lift;
    float ui_fit; uint out_kind; uint base_space; uint over_space; float paper_nits; uint over_on;
};
Texture2D<float4> scene : register(t0);
Texture2D<float4> over : register(t1);
SamplerState smooth_ : register(s0);
static const float m1 = 2610.0 / 16384.0;
static const float m2 = 2523.0 / 4096.0 * 128.0;
static const float c1 = 3424.0 / 4096.0;
static const float c2 = 2413.0 / 4096.0 * 32.0;
static const float c3 = 2392.0 / 4096.0 * 32.0;
// Rec.709 primaries to Rec.2020, row-major, applied as mul(M, c).
static const float3x3 p709_to_p2020 = float3x3(
    0.6274039, 0.3292830, 0.0433131,
    0.0690973, 0.9195404, 0.0113623,
    0.0163914, 0.0880133, 0.8955953);
// And back, for the SDR output: a Rec.2020 colour outside Rec.709 comes out
// with a negative channel.
static const float3x3 p2020_to_p709 = float3x3(
    1.6604910, -0.5876411, -0.0728499,
    -0.1245505, 1.1328999, -0.0083494,
    -0.0181508, -0.1005789, 1.1187297);
// Where the SDR output's shoulder starts, with 1.0 = SDR white.
static const float sdr_knee = 0.75;
// One colour of a plane to linear light in Rec.2020, in nits.
float3 decode(float3 c, uint space) {
    // half-float planes may carry NaN, which is not light
    c = isnan(c) ? float3(0, 0, 0) : c;
    if (space == 1) {
        // scRGB states the colours outside Rec.709 with negative channels.
        // they are real colours until the matrix has run; only what is still
        // negative in Rec.2020 is no light (cut before the matrix, every
        // wide colour fell back onto the edge of Rec.709)
        return max(mul(p709_to_p2020, c * 80.0), 0);
    }
    // in the other spaces a negative is no light
    c = max(c, 0);
    if (space == 2) {
        float3 p = pow(saturate(c), 1.0 / m2);
        return pow(max(p - c1, 0) / (c2 - c3 * p), 1.0 / m1) * 10000.0;
    }
    if (space == 3) {
        return mul(p709_to_p2020, c * paper_nits);
    }
    // dxgi's G22 is a pure 2.2 power, not the piecewise srgb curve
    return mul(p709_to_p2020, pow(c, 2.2) * paper_nits);
}
float3 pq_encode(float3 nits) {
    float3 p = pow(saturate(nits / 10000.0), m1);
    return pow((c1 + c2 * p) / (1.0 + c3 * p), m2);
}
// One colour of a plane as the output takes it. For the HDR10 output that is
// its light in Rec.2020, in nits. For the SDR output the same light goes back
// to Rec.709 with 1.0 = paper white: BT.2408 puts HDR reference white on SDR
// white, so dividing by the paper white is the standard mapping. A plane
// decoded from an HDR space (1 or 2) then gets the shoulder per channel, which
// leaves everything up to the knee as it is and only shapes what is above; a
// plane from an SDR space (0 or 3) gets none, so an 8-bit interface over an
// HDR scene keeps its exact colours (the shoulder over the whole blend would
// put its white at 244).
float3 light(float3 c, uint space) {
    float3 nits = decode(c, space);
    if (out_kind != 2) {
        return nits;
    }
    float3 x = max(mul(p2020_to_p709, nits) / max(paper_nits, 1.0), 0);
    if (space == 1 || space == 2) {
        // the value itself up to the knee, then the rest of the range
        // approached and never reached
        x = min(x, sdr_knee) + (1.0 - sdr_knee) * (1.0 - exp(-max(x - sdr_knee, 0) / (1.0 - sdr_knee)));
    }
    return x;
}
struct V { float4 at : SV_Position; float2 uv : TEXCOORD0; };
[RootSignature(RS)]
V vs(uint id : SV_VertexID) {
    V v;
    v.uv = float2((id << 1) & 2, id & 2);
    v.at = float4(v.uv * float2(2, -2) + float2(-1, 1), 0, 1);
    return v;
}
// A plane at screen position `uv`: its source rectangle stretched over its
// place, nothing (zero) outside that place.
float4 plane(Texture2D<float4> t, float4 source, float4 place, float2 uv) {
    float2 f = (uv - place.xy) / (place.zw - place.xy);
    if (any(f < 0) || any(f > 1)) return 0;
    return t.SampleLevel(smooth_, lerp(source.xy, source.zw, f), 0);
}
[RootSignature(RS)]
// Bit-level NaN/Inf-safe saturate (ported from a downstream runtime fork, commit 33c21b9):
// plain saturate(NaN) evaluates to 0.0 (black specks / black sun).
float clean1(float x) {
#if CLEAN
    return (asuint(x) & 0x7FFFFFFFu) > 0x7F800000u ? 1.0 : saturate(x);
#else
    return saturate(x);
#endif
}
float3 clean(float3 x) {
    return float3(clean1(x.r), clean1(x.g), clean1(x.b));
}
float4 ps(V v) : SV_Target {
    float4 s = plane(scene, scene_source, scene_place, v.uv);
    // out_kind 3: one plane alone onto a float swap chain (a packed float
    // scene no chain takes, R11G11B10 or R9G9B9E5), unclamped, as a copy
    // into a chain of its family would show it; a NaN is no light.
    if (out_kind == 3) {
        return float4(isnan(s.rgb) ? float3(0, 0, 0) : s.rgb, 1);
    }
    // Preserve bright and saturated highlights. The overlay is blended only
    // afterwards, so opaque phone/interface pixels retain their own colour.
    // (Display-space: on the original path only, not on an HDR plane's
    // codes.)
    if (out_kind == 0) {
        float dark = saturate(1.0 - 2.0 * max(s.r, max(s.g, s.b)));
        s.rgb += shadow_lift * dark * dark;
    }
    float2 ouv = v.uv;
    float inside = 1.0;
    if (ui_fit > 0.0 && ui_fit < 1.0) {
        // Map the centered ui_fit-wide band onto the interface's whole width;
        // outside the band the plane reads as absent and the scene stands.
        ouv.x = (v.uv.x - 0.5) / ui_fit + 0.5;
        inside = (ouv.x >= 0.0 && ouv.x <= 1.0) ? 1.0 : 0.0;
    }
    float4 o = (has_over != 0 ? plane(over, over_source, over_place, ouv) : 0) * inside;
    if (out_kind == 0) {
        return float4(clean(o.rgb + s.rgb * (1 - clean1(o.a))), 1);
    }
    bool with_over = over_on != 0 && has_over != 0;
    float a = with_over ? clean1(o.a) : 0;
    float3 over_light = float3(0, 0, 0);
    if (with_over) {
        if (over_space == 1 || over_space == 3) {
            // linear light is homogeneous: the premultiplied value decodes
            // as it is, additive pixels (alpha 0, colour above 0) included.
            // (on the way to SDR a scRGB interface gets its shoulder on the
            // premultiplied value: exact up to the knee, and a half-covered
            // pixel brighter than that comes out a little brighter than the
            // curve over its straight colour would make it.)
            over_light = light(o.rgb, over_space);
        } else {
            // the interface plane is premultiplied; a gamma curve over a
            // premultiplied value would darken its edges, so decode the
            // straight colour and scale. whatever premultiplied colour is
            // beyond what the alpha covers is additive light, as in the SDR
            // branch, and is decoded on its own.
            float3 covered = saturate(o.rgb / max(a, 1e-4));
            float3 extra = max(o.rgb - covered * a, 0);
            over_light = light(covered, over_space) * a + light(extra, over_space);
        }
    }
    float3 scene_light = light(s.rgb, base_space);
    // the same blend in linear light for both outputs
    float3 sum = over_light + scene_light * (1 - a);
    if (out_kind == 2) {
        // dxgi's G22 again: a pure 2.2 power
        return float4(pow(saturate(sum), 1.0 / 2.2), 1);
    }
    return float4(pq_encode(sum), 1);
}
"#;

/// Whether the composer's clamp keeps a NaN from coming out black
/// (`VICTORY_COMPOSE_NAN=0`: plain `saturate`, as before).
fn clean() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_COMPOSE_NAN").is_none_or(|v| v != "0"))
}

pub(crate) struct Composer {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    views: Vec<ID3D12DescriptorHeap>,
    step: u32,
    format: DXGI_FORMAT,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Composer {}
// SAFETY: as above.
unsafe impl Sync for Composer {}

fn compile(entry: PCSTR, target: PCSTR) -> windows::core::Result<ID3DBlob> {
    let source = format!("#define CLEAN {}\n{SOURCE}", u8::from(clean()));
    // The system's compiler, then DXC (`crate::hlsl::compile_for`).
    // SAFETY: both are NUL-terminated literals of our own.
    let (entry, target) = unsafe { (entry.to_string().unwrap_or_default(), target.to_string().unwrap_or_default()) };
    crate::hlsl::blob(&crate::hlsl::compile_for("compose", &source, &entry, &target)?)
}

/// The aspect the interface is kept at on a wider output (`VICTORY_UI_LETTERBOX=16x9`, or a bare ratio; `0` or anything unparseable: none), read once. Series X's interface composite (`draw.rs`) and Series S's two-plane composer both use it.
///
/// unset leaves both paths exactly as they were: no band, so the composer's
/// fit constant stays 0 and the shader takes its original path.
pub(crate) fn ui_aspect() -> Option<f32> {
    static ASPECT: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *ASPECT.get_or_init(|| {
        std::env::var("VICTORY_UI_LETTERBOX")
            .ok()
            .and_then(|v| {
                let v = v.trim().to_owned();
                match v.split_once(['x', 'X']) {
                    Some((w, h)) => {
                        Some(w.trim().parse::<f32>().ok()? / h.trim().parse::<f32>().ok()?)
                    }
                    None => v.parse::<f32>().ok(),
                }
            })
            // a zero, negative, nan or infinite ratio is a way of saying no
            .filter(|a| a.is_finite() && *a > 0.0)
    })
}

/// The pixels of a `width` x `height` output the interface fills when it is kept at its aspect: (left, band width). `None` when no aspect is asked for, or the output is not wider than it.
pub(crate) fn ui_band(width: u32, height: u32) -> Option<(u32, u32)> {
    band(ui_aspect()?, width, height)
}

/// The band maths on its own so it can be tested without the environment. the
/// band is rounded to whole pixels and centred; an output no wider than the
/// band has nothing to letterbox.
fn band(aspect: f32, width: u32, height: u32) -> Option<(u32, u32)> {
    if width == 0 || height == 0 || !aspect.is_finite() || aspect <= 0.0 {
        return None;
    }
    let band = ((height as f32 * aspect).round() as u32).max(1);
    if band >= width {
        return None;
    }
    Some(((width - band) / 2, band))
}

impl Composer {
    pub(crate) fn new(host: &Host, format: DXGI_FORMAT) -> windows::core::Result<Self> {
        Self::for_device(&host.device, format)
    }

    /// The back buffer format its pipeline draws into.
    pub(crate) fn format(&self) -> DXGI_FORMAT {
        self.format
    }

    fn for_device(
        device: &ID3D12Device,
        format: DXGI_FORMAT,
    ) -> windows::core::Result<Self> {
        Self::with_entry(device, format, s!("ps"))
    }

    fn with_entry(
        device: &ID3D12Device,
        format: DXGI_FORMAT,
        entry: PCSTR,
    ) -> windows::core::Result<Self> {
        let (vs, ps) = (
            compile(s!("vs"), s!("vs_5_1"))?,
            compile(entry, s!("ps_5_1"))?,
        );
        // SAFETY: the blobs' own bytes, alive through the calls.
        unsafe {
            let bytes = |b: &ID3DBlob| {
                std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize())
            };
            crate::pipeline::samplers::know_own(device, bytes(&vs));
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes(&vs))?;
            let code = |b: &ID3DBlob| D3D12_SHADER_BYTECODE {
                pShaderBytecode: b.GetBufferPointer(),
                BytecodeLength: b.GetBufferSize(),
            };
            let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                VS: code(&vs),
                PS: code(&ps),
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                ..Default::default()
            };
            desc.RTVFormats[0] = format;
            desc.BlendState.RenderTarget[0].RenderTargetWriteMask =
                D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
            let pso = device.CreateGraphicsPipelineState(&desc)?;
            Ok(Composer {
                root,
                pso,
                views: Vec::new(),
                step: device
                    .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV),
                format,
            })
        }
    }

    /// Each presenter command-list slot owns its own pair of SRVs. The swap
    /// chain may have several outstanding presents; the slot is selected by
    /// the completion fence, and its descriptors are only overwritten on reuse.
    pub(crate) fn record(
        &mut self,
        host: &Host,
        slot: usize,
        list: &ID3D12GraphicsCommandList,
        base: (&ID3D12Resource, DXGI_FORMAT, Placement),
        overlay: Option<(&ID3D12Resource, DXGI_FORMAT, Placement)>,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        hdr: Option<crate::hdr::Compose>,
    ) -> windows::core::Result<()> {
        let mut constants = [0u32; CONSTANTS as usize];
        let planes = [Some(base), overlay];
        for (i, plane) in planes.iter().enumerate() {
            let Some((resource, _, placement)) = plane else { continue };
            // SAFETY: a live resource.
            let desc = unsafe { resource.GetDesc() };
            for (k, v) in placement.uv(desc.Width, desc.Height).into_iter().enumerate() {
                constants[i * 8 + k] = v.to_bits();
            }
        }
        constants[16] = u32::from(overlay.is_some());
        constants[17] = shadow_lift().to_bits();
        while self.views.len() <= slot {
            let heap = unsafe {
                host.device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 2,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })?
            };
            self.views.push(heap);
        }
        let views = &self.views[slot];
        // SAFETY: an open list; the views are made in slots no frame in flight
        // reads; live textures.
        unsafe {
            let (cpu, gpu) = (
                views.GetCPUDescriptorHandleForHeapStart(),
                views.GetGPUDescriptorHandleForHeapStart(),
            );
            for (i, plane) in planes.iter().enumerate() {
                let at = D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: cpu.ptr + (i * self.step as usize),
                };
                // No second plane: an empty view (the shader does not read it).
                let (resource, format) = plane.map_or((None, DXGI_FORMAT_R8G8B8A8_UNORM), |(r, f, _)| (Some(r), f));
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV {
                            MipLevels: 1,
                            ..Default::default()
                        },
                    },
                };
                crate::host::settle();
                host.device.CreateShaderResourceView(resource, Some(&desc), at);
            }
            let rtv = host.rtv(Some(back), None);
            list.OMSetRenderTargets(1, Some(&rtv), false, None);
            list.SetDescriptorHeaps(&[Some(views.clone())]);
            list.SetGraphicsRootSignature(&self.root);
            list.SetPipelineState(&self.pso);
            // The band the interface keeps at its console aspect on this
            // output: its share of the width (< 1 only on a wider screen),
            // 0 to leave the shader on its original path.
            let fit = ui_band(width, height).map_or(0.0, |(_, band)| band as f32 / width as f32);
            // (the same band maths places the series x interface draw.)
            // the last six constants are the shader's band and HDR ones; all
            // zero but the fit with hdr off, which leaves the shader on its
            // original path. with hdr on the second says what is written (PQ
            // for the HDR10 chain, or SDR on the way down).
            let tail: [u32; 6] = match hdr {
                Some(h) => [
                    fit.to_bits(),
                    h.out as u32,
                    h.base as u32,
                    h.over as u32,
                    h.paper_nits.to_bits(),
                    h.over_on as u32,
                ],
                // One plane alone onto a float back buffer: kept above one
                // (`out_kind` 3), as upstream's single-plane composer did.
                None if overlay.is_none() && back.GetDesc().Format == DXGI_FORMAT_R16G16B16A16_FLOAT => {
                    [fit.to_bits(), 3, 0, 0, 0, 0]
                }
                None => [fit.to_bits(), 0, 0, 0, 0, 0],
            };
            constants[PLANE_CONSTANTS as usize..].copy_from_slice(&tail);
            // SAFETY: the pointer is to `CONSTANTS` live u32, as many as the root signature declares.
            list.SetGraphicsRoot32BitConstants(0, CONSTANTS, constants.as_ptr().cast(), 0);
            list.SetGraphicsRootDescriptorTable(1, gpu);
            list.IASetPrimitiveTopology(
                windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
            );
            list.RSSetViewports(&[D3D12_VIEWPORT {
                Width: width as f32,
                Height: height as f32,
                MaxDepth: 1.0,
                ..Default::default()
            }]);
            list.RSSetScissorRects(&[windows::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: width as i32,
                bottom: height as i32,
            }]);
            list.DrawInstanced(3, 1, 0, 0);
        }
        Ok(())
    }
}

/// Select a legal float-sampled view of a display plane, preserving a typed
/// resource's format. Typeless resources use the corresponding display type.
/// sRGB planes are read as plain UNORM: the bytes go to the screen as they
/// are, as a one-plane present's copy does, not decoded to linear first.
pub(crate) fn view(d: &D3D12_RESOURCE_DESC) -> Option<DXGI_FORMAT> {
    if d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || d.DepthOrArraySize != 1
        || d.SampleDesc.Count != 1
        || d.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
    {
        return None;
    }
    match d.Format.0 {
        9 => Some(DXGI_FORMAT_R16G16B16A16_FLOAT),
        23 => Some(DXGI_FORMAT_R10G10B10A2_UNORM),
        27 | 29 => Some(DXGI_FORMAT_R8G8B8A8_UNORM),
        90 | 91 => Some(DXGI_FORMAT_B8G8R8A8_UNORM),
        92 | 93 => Some(DXGI_FORMAT_B8G8R8X8_UNORM),
        10 | 11 | 13 | 24 | 26 | 28 | 31 | 67 | 87 | 88 => Some(d.Format),
        _ => None,
    }
}

#[cfg(all(test, feature = "diagnostics"))]
mod tests {
    use super::*;

    #[test]
    fn shadow_lift_preserves_highlights_and_opaque_ui_on_warp() {
        use crate::indirect::tests::WarpHarness;
        // Black, dark gray, a bright neutral, a saturated highlight, opaque
        // phone/UI, and a translucent overlay over black, respectively.
        let scenes = [
            [0.0; 4],
            [0.1, 0.1, 0.1, 1.0],
            [0.8, 0.8, 0.8, 1.0],
            [0.8, 0.0, 0.0, 1.0],
            [0.0; 4],
            [0.0; 4],
        ];
        let overlays = [
            [0.0; 4],
            [0.0; 4],
            [0.0; 4],
            [0.0; 4],
            [0.1, 0.2, 0.3, 1.0],
            [0.0, 0.25, 0.0, 0.5],
        ];
        for lift in [0.0f32, 0.03, 0.12, 0.3] {
            let mut gpu = WarpHarness::new().expect("a D3D12 WARP adapter");
            let format = DXGI_FORMAT_R8G8B8A8_UNORM;
            let composer = Composer::for_device(&gpu.device, format).unwrap();
            let (readback, mapped, _) = gpu.shared_buffer(256);
            // SAFETY: every resource and descriptor remains alive until the
            // harness fence completes; all transitions and view formats agree.
            unsafe {
                let texture = || {
                    let mut texture = None;
                    gpu.device
                        .CreateCommittedResource(
                            &D3D12_HEAP_PROPERTIES {
                                Type: D3D12_HEAP_TYPE_DEFAULT,
                                ..Default::default()
                            },
                            D3D12_HEAP_FLAG_NONE,
                            &D3D12_RESOURCE_DESC {
                                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                                Width: 6,
                                Height: 1,
                                DepthOrArraySize: 1,
                                MipLevels: 1,
                                Format: format,
                                SampleDesc: DXGI_SAMPLE_DESC {
                                    Count: 1,
                                    Quality: 0,
                                },
                                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                                ..Default::default()
                            },
                            D3D12_RESOURCE_STATE_RENDER_TARGET,
                            None,
                            &mut texture,
                        )
                        .unwrap();
                    texture.unwrap()
                };
                let base: ID3D12Resource = texture();
                let overlay = texture();
                let output = texture();
                let rtvs: ID3D12DescriptorHeap = gpu
                    .device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                        NumDescriptors: 3,
                        ..Default::default()
                    })
                    .unwrap();
                let views: ID3D12DescriptorHeap = gpu
                    .device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 2,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        ..Default::default()
                    })
                    .unwrap();
                let rtv_step = gpu
                    .device
                    .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV)
                    as usize;
                let rtv = |i| D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: rtvs.GetCPUDescriptorHandleForHeapStart().ptr + i * rtv_step,
                };
                let l = &gpu.list;
                for (i, resource) in [&base, &overlay, &output].iter().enumerate() {
                    gpu.device.CreateRenderTargetView(*resource, None, rtv(i));
                }
                for (i, colors) in [&scenes, &overlays].iter().enumerate() {
                    for (x, color) in colors.iter().enumerate() {
                        l.ClearRenderTargetView(
                            rtv(i),
                            color,
                            Some(&[windows::Win32::Foundation::RECT {
                                left: x as i32,
                                right: x as i32 + 1,
                                top: 0,
                                bottom: 1,
                            }]),
                        );
                    }
                }
                let srv_step = gpu
                    .device
                    .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                    as usize;
                for (i, resource) in [&base, &overlay].iter().enumerate() {
                    gpu.device.CreateShaderResourceView(
                        *resource,
                        None,
                        D3D12_CPU_DESCRIPTOR_HANDLE {
                            ptr: views.GetCPUDescriptorHandleForHeapStart().ptr + i * srv_step,
                        },
                    );
                }
                crate::barstat::rb(&l, &[
                    crate::host::transition(
                        &base,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                    ),
                    crate::host::transition(
                        &overlay,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                    ),
                ]);
                l.OMSetRenderTargets(1, Some(&rtv(2)), false, None);
                l.SetDescriptorHeaps(&[Some(views.clone())]);
                l.SetGraphicsRootSignature(&composer.root);
                l.SetPipelineState(&composer.pso);
                // Both planes whole over the whole screen, then the lift.
                let mut constants = [0u32; CONSTANTS as usize];
                for (i, v) in Placement::WHOLE.uv(1, 1).into_iter().cycle().take(16).enumerate() {
                    constants[i] = v.to_bits();
                }
                constants[16] = 1;
                constants[17] = lift.to_bits();
                l.SetGraphicsRoot32BitConstants(0, CONSTANTS, constants.as_ptr().cast(), 0);
                l.SetGraphicsRootDescriptorTable(1, views.GetGPUDescriptorHandleForHeapStart());
                l.IASetPrimitiveTopology(
                    windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
                );
                l.RSSetViewports(&[D3D12_VIEWPORT {
                    Width: 6.0,
                    Height: 1.0,
                    MaxDepth: 1.0,
                    ..Default::default()
                }]);
                l.RSSetScissorRects(&[windows::Win32::Foundation::RECT {
                    left: 0,
                    right: 6,
                    top: 0,
                    bottom: 1,
                }]);
                l.DrawInstanced(3, 1, 0, 0);
                crate::barstat::rb(&l, &[crate::host::transition(
                    &output,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                let destination = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&readback),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: format,
                                Width: 6,
                                Height: 1,
                                Depth: 1,
                                RowPitch: 256,
                            },
                        },
                    },
                };
                let source = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&output),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: 0,
                    },
                };
                l.CopyTextureRegion(&destination, 0, 0, 0, &source, None);
                gpu.submit_and_wait();
                let actual = std::slice::from_raw_parts(mapped, 24);
                // Render-target clears quantize the input before composition.
                let quantize = |v: f32| (v * 255.0).round() / 255.0;
                for x in 0..6 {
                    let s = scenes[x].map(quantize);
                    let o = overlays[x].map(quantize);
                    let dark = (1.0 - 2.0 * s[0].max(s[1]).max(s[2])).clamp(0.0, 1.0);
                    for channel in 0..4 {
                        let expected = if channel == 3 {
                            255
                        } else {
                            ((o[channel] + (s[channel] + lift * dark * dark) * (1.0 - o[3]))
                                .clamp(0.0, 1.0)
                                * 255.0)
                                .round() as u8
                        };
                        assert!(
                            actual[x * 4 + channel].abs_diff(expected) <= 1,
                            "lift={lift}, pixel={x}, channel={channel}: {actual:?}, expected {expected}"
                        );
                    }
                }
                eprintln!("shadow lift {lift}: WARP RGBA {actual:?}");
            }
        }
    }

    #[test]
    fn composes_scaled_premultiplied_plane_on_gpu() {
        check_composite(DXGI_FORMAT_R8G8B8A8_UNORM);
    }

    #[test]
    fn composes_bgrx_scene_with_rgba_overlay() {
        check_composite(DXGI_FORMAT_B8G8R8X8_UNORM);
    }

    #[test]
    fn bgrx_plane_selects_a_typed_view() {
        for (storage, expected) in [
            (DXGI_FORMAT_B8G8R8X8_TYPELESS, DXGI_FORMAT_B8G8R8X8_UNORM),
            (DXGI_FORMAT_B8G8R8X8_UNORM, DXGI_FORMAT_B8G8R8X8_UNORM),
            (
                DXGI_FORMAT_B8G8R8X8_UNORM_SRGB,
                DXGI_FORMAT_B8G8R8X8_UNORM_SRGB,
            ),
        ] {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                DepthOrArraySize: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Format: storage,
                ..Default::default()
            };
            assert_eq!(view(&desc), Some(expected));
        }
    }

    fn check_composite(base_format: DXGI_FORMAT) {
        let Some(host) = crate::host::host() else {
            eprintln!("skipping display-plane readback: no D3D12 device");
            return;
        };
        let format = DXGI_FORMAT_R8G8B8A8_UNORM;
        let mut compositor = Composer::new(host, format).unwrap();
        let list = host.new_list().unwrap();
        let texture = |width: u64, format: DXGI_FORMAT| -> ID3D12Resource {
            let mut resource = None;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: width,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            unsafe {
                host.device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_DEFAULT,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                        None,
                        &mut resource,
                    )
                    .unwrap()
            };
            resource.unwrap()
        };
        // A half-red base at one resolution. The overlay at output resolution
        // contains transparent, half-opaque green and fully opaque blue pixels.
        let base = texture(1, base_format);
        let overlay = texture(3, format);
        let output = texture(3, format);
        let target = D3D12_RESOURCE_STATE_RENDER_TARGET;
        let read = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
        let cmds = &list.list;
        unsafe {
            cmds.ClearRenderTargetView(host.rtv(Some(&base), None), &[0.5, 0.0, 0.0, 1.0], None);
            let overlay_rtv = host.rtv(Some(&overlay), None);
            let colors = [
                [0.0, 0.0, 0.0, 0.0],
                [0.0, 0.5, 0.0, 0.5],
                [0.0, 0.0, 1.0, 1.0],
            ];
            for (i, color) in colors.iter().enumerate() {
                let rect = windows::Win32::Foundation::RECT {
                    left: i as i32,
                    right: i as i32 + 1,
                    top: 0,
                    bottom: 1,
                };
                cmds.ClearRenderTargetView(overlay_rtv, color, Some(&[rect]));
            }
            crate::barstat::rb(&cmds, &[
                crate::host::transition(&base, target, read),
                crate::host::transition(&overlay, target, read),
            ]);
            compositor
                .record(
                    host,
                    0,
                    cmds,
                    (&base, view(&base.GetDesc()).expect("sampled display plane"), Placement::WHOLE),
                    Some((&overlay, format, Placement::WHOLE)),
                    &output,
                    (3, 1),
                    None,
                )
                .unwrap();
            crate::barstat::rb(&cmds, &[crate::host::transition(
                &output,
                target,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            let (buffer, footprint) =
                crate::capture::read_back(&host.device, cmds, &output).unwrap();
            list.close();
            host.execute(&[&list]);
            host.device.GetDeviceRemovedReason().unwrap();
            let mut mapped = std::ptr::null_mut();
            buffer.Map(0, None, Some(&mut mapped)).unwrap();
            let start = mapped.cast::<u8>().add(footprint.Offset as usize);
            let pixels: [u8; 12] = std::slice::from_raw_parts(start, 12).try_into().unwrap();
            buffer.Unmap(0, None);
            for (actual, expected) in pixels
                .iter()
                .zip([128, 0, 0, 255, 64, 128, 0, 255, 0, 0, 255, 255])
            {
                assert!(
                    actual.abs_diff(expected) <= 1,
                    "unexpected composite {pixels:?}"
                );
            }
            eprintln!("D3D12 display-plane readback RGBA: {pixels:?}");
        }
    }

    /// the encoder the shader implements, for the expected code of a constant.
    fn pq_encode(nits: f32) -> f32 {
        let (m1, m2) = (2610.0 / 16384.0, 2523.0 / 4096.0 * 128.0);
        let (c1, c2, c3) = (3424.0 / 4096.0, 2413.0 / 4096.0 * 32.0, 2392.0 / 4096.0 * 32.0);
        let p = (nits / 10000.0f32).clamp(0.0, 1.0).powf(m1);
        ((c1 + c2 * p) / (1.0 + c3 * p)).powf(m2)
    }

    #[test]
    fn encodes_sdr_white_as_paper_white_pq_on_gpu() {
        let Some(host) = crate::host::host() else {
            eprintln!("skipping hdr10 compose readback: no D3D12 device");
            return;
        };
        let texture = |format: DXGI_FORMAT| -> ID3D12Resource {
            let mut resource = None;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 1,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            // SAFETY: a valid description and an out pointer of ours.
            unsafe {
                host.device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_DEFAULT,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                        None,
                        &mut resource,
                    )
                    .unwrap()
            };
            resource.unwrap()
        };
        let sdr = DXGI_FORMAT_R8G8B8A8_UNORM;
        let out = DXGI_FORMAT_R10G10B10A2_UNORM;
        let mut compositor = Composer::new(host, out).unwrap();
        let list = host.new_list().unwrap();
        let (base, output) = (texture(sdr), texture(out));
        let cmds = &list.list;
        let target = D3D12_RESOURCE_STATE_RENDER_TARGET;
        // SAFETY: an open list over textures made above, alive to the end.
        unsafe {
            cmds.ClearRenderTargetView(host.rtv(Some(&base), None), &[1.0, 1.0, 1.0, 1.0], None);
            cmds.ResourceBarrier(&[crate::host::transition(
                &base,
                target,
                D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            )]);
            let hdr = crate::hdr::Compose {
                base: crate::hdr::Space::Gamma22,
                over: crate::hdr::Space::Gamma22,
                over_on: false,
                paper_nits: 203.0,
                out: crate::hdr::Out::Pq,
            };
            // no interface plane: the base stands in for both views
            compositor
                .record(
                    host,
                    0,
                    cmds,
                    (&base, sdr, Placement::WHOLE),
                    None,
                    &output,
                    (1, 1),
                    Some(hdr),
                )
                .unwrap();
            cmds.ResourceBarrier(&[crate::host::transition(
                &output,
                target,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            let (buffer, footprint) =
                crate::capture::read_back(&host.device, cmds, &output).unwrap();
            list.close();
            host.execute(&[&list]);
            host.device.GetDeviceRemovedReason().unwrap();
            let mut mapped = std::ptr::null_mut();
            buffer.Map(0, None, Some(&mut mapped)).unwrap();
            let start = mapped.cast::<u8>().add(footprint.Offset as usize);
            let word = u32::from_le_bytes(std::slice::from_raw_parts(start, 4).try_into().unwrap());
            buffer.Unmap(0, None);
            // white through the 709 to 2020 matrix keeps rows summing to one,
            // so the red channel lands on the paper white level
            let red = (word & 0x3ff) as f32;
            let expected = pq_encode(203.0) * 1023.0;
            assert!(
                (red - expected).abs() <= 2.0,
                "red code {red}, expected {expected}"
            );
        }
    }

    /// One pixel of a `plane` format texture cleared to `colour`, alone
    /// through the composer into one pixel of an `out` format texture: the
    /// little-endian word read back from it.
    fn one_pixel(
        host: &Host,
        plane: DXGI_FORMAT,
        colour: [f32; 4],
        out: DXGI_FORMAT,
        hdr: crate::hdr::Compose,
    ) -> u32 {
        let texture = |format: DXGI_FORMAT| -> ID3D12Resource {
            let mut resource = None;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 1,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            // SAFETY: a valid description and an out pointer of ours.
            unsafe {
                host.device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_DEFAULT,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                        None,
                        &mut resource,
                    )
                    .unwrap()
            };
            resource.unwrap()
        };
        let mut compositor = Composer::new(host, out).unwrap();
        let list = host.new_list().unwrap();
        let (base, output) = (texture(plane), texture(out));
        let cmds = &list.list;
        let target = D3D12_RESOURCE_STATE_RENDER_TARGET;
        // SAFETY: an open list over textures made above, alive to the end.
        unsafe {
            cmds.ClearRenderTargetView(host.rtv(Some(&base), None), &colour, None);
            cmds.ResourceBarrier(&[crate::host::transition(
                &base,
                target,
                D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            )]);
            // no interface plane: the base stands in for both views
            compositor
                .record(
                    host,
                    0,
                    cmds,
                    (&base, plane, Placement::WHOLE),
                    None,
                    &output,
                    (1, 1),
                    Some(hdr),
                )
                .unwrap();
            cmds.ResourceBarrier(&[crate::host::transition(
                &output,
                target,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            let (buffer, footprint) =
                crate::capture::read_back(&host.device, cmds, &output).unwrap();
            list.close();
            host.execute(&[&list]);
            host.device.GetDeviceRemovedReason().unwrap();
            let mut mapped = std::ptr::null_mut();
            buffer.Map(0, None, Some(&mut mapped)).unwrap();
            let start = mapped.cast::<u8>().add(footprint.Offset as usize);
            let word = u32::from_le_bytes(std::slice::from_raw_parts(start, 4).try_into().unwrap());
            buffer.Unmap(0, None);
            word
        }
    }

    /// The way down: the title's HDR plane into an SDR back buffer.
    #[test]
    fn converts_hdr_down_to_sdr_on_gpu() {
        let Some(host) = crate::host::host() else {
            eprintln!("skipping sdr-out compose readback: no D3D12 device");
            return;
        };
        let sdr = DXGI_FORMAT_R8G8B8A8_UNORM;
        let down = |space: crate::hdr::Space| crate::hdr::Compose {
            base: space,
            over: space,
            over_on: false,
            paper_nits: 203.0,
            out: crate::hdr::Out::Sdr,
        };
        // PQ code 594 of 1023 is HDR reference white, 203 nits: it lands on
        // SDR white, which the shoulder puts at 0.908, code 244
        let white = 594.0 / 1023.0;
        let word = one_pixel(
            host,
            DXGI_FORMAT_R10G10B10A2_UNORM,
            [white, white, white, 1.0],
            sdr,
            down(crate::hdr::Space::Pq2020),
        );
        for channel in &word.to_le_bytes()[..3] {
            assert!(channel.abs_diff(244) <= 1, "hdr white came down as {:?}", word.to_le_bytes());
        }
        // an SDR plane on the same way gets no shoulder: white stays white
        let word = one_pixel(host, sdr, [1.0; 4], sdr, down(crate::hdr::Space::Gamma22));
        assert_eq!(word.to_le_bytes(), [255; 4]);
        // and a grey keeps its code through both matrices and both curves
        let grey = 128.0 / 255.0;
        let word = one_pixel(host, sdr, [grey, grey, grey, 1.0], sdr, down(crate::hdr::Space::Gamma22));
        for channel in &word.to_le_bytes()[..3] {
            assert!(channel.abs_diff(128) <= 1, "sdr grey came down as {:?}", word.to_le_bytes());
        }
    }

    /// A scRGB colour outside Rec.709 reaches the HDR10 output as it is.
    #[test]
    fn keeps_scrgb_colours_outside_rec709_on_gpu() {
        let Some(host) = crate::host::host() else {
            eprintln!("skipping scrgb compose readback: no D3D12 device");
            return;
        };
        // Rec.2020's own green at 80 nits, as scRGB states it: red and blue negative
        let m = crate::hdr::P2020_TO_P709;
        let green = [m[0][1] as f32, m[1][1] as f32, m[2][1] as f32, 1.0];
        let word = one_pixel(
            host,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            green,
            DXGI_FORMAT_R10G10B10A2_UNORM,
            crate::hdr::Compose {
                base: crate::hdr::Space::Linear709,
                over: crate::hdr::Space::Linear709,
                over_on: false,
                paper_nits: 203.0,
                out: crate::hdr::Out::Pq,
            },
        );
        let (r, g, b) = (word & 0x3ff, (word >> 10) & 0x3ff, (word >> 20) & 0x3ff);
        // green alone at 80 nits is code 497. with the negatives cut before
        // the matrix, red came out near code 400 and blue near 290; what a
        // half float cannot hold of the colour stays under 1 nit (code 153)
        assert!(g.abs_diff(497) <= 2, "green code {g}");
        assert!(r < 153 && b < 153, "red {r} and blue {b} should be next to nothing");
    }

    /// One plane, part of it shown (a dynamic resolution's source
    /// rectangle), then all of it in the right half of the screen.
    #[test]
    fn shows_a_planes_source_rectangle_in_its_place() {
        let Some(host) = crate::host::host() else {
            eprintln!("skipping display-plane readback: no D3D12 device");
            return;
        };
        let format = DXGI_FORMAT_R8G8B8A8_UNORM;
        let mut composer = Composer::new(host, format).unwrap();
        let texture = |width: u64| -> ID3D12Resource {
            let mut resource = None;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: width,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            // SAFETY: a description and an out pointer of ours.
            unsafe {
                host.device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                        None,
                        &mut resource,
                    )
                    .unwrap()
            };
            resource.unwrap()
        };
        let mut shown = |placement: Placement| -> [u8; 8] {
            let list = host.new_list().unwrap();
            // Red, green, blue, white.
            let base = texture(4);
            let output = texture(2);
            let (target, read) = (D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
            let cmds = &list.list;
            // SAFETY: an open list and live textures of ours.
            unsafe {
                let rtv = host.rtv(Some(&base), None);
                let colors = [[1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0], [1.0; 4]];
                for (i, color) in colors.iter().enumerate() {
                    let rect = windows::Win32::Foundation::RECT { left: i as i32, right: i as i32 + 1, top: 0, bottom: 1 };
                    cmds.ClearRenderTargetView(rtv, color, Some(&[rect]));
                }
                cmds.ResourceBarrier(&[crate::host::transition(&base, target, read)]);
                composer.record(host, 0, cmds, (&base, format, placement), None, &output, (2, 1), None).unwrap();
                cmds.ResourceBarrier(&[crate::host::transition(&output, target, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                let (buffer, footprint) = crate::capture::read_back(&host.device, cmds, &output).unwrap();
                list.close();
                host.execute(&[&list]);
                host.device.GetDeviceRemovedReason().unwrap();
                let mut mapped = std::ptr::null_mut();
                buffer.Map(0, None, Some(&mut mapped)).unwrap();
                let start = mapped.cast::<u8>().add(footprint.Offset as usize);
                let pixels = std::slice::from_raw_parts(start, 8).try_into().unwrap();
                buffer.Unmap(0, None);
                pixels
            }
        };
        // Texels 1 and 2 (green, blue) over the two pixels of the screen.
        assert_eq!(
            shown(Placement { source: Some([1, 0, 3, 1]), dest: None }),
            [0, 255, 0, 255, 0, 0, 255, 255]
        );
        // The first texel alone, in the right half: black, then red.
        assert_eq!(
            shown(Placement { source: Some([0, 0, 1, 1]), dest: Some([0.5, 0.0, 1.0, 1.0]) }),
            [0, 0, 0, 255, 255, 0, 0, 255]
        );
    }
}

/// The shader's text against the reference numbers in hdr.rs; no card needed.
#[cfg(test)]
mod shader_tests {
    use super::SOURCE;

    /// The nine numbers of a `float3x3` constant of the shader, by its name.
    fn matrix(name: &str) -> [[f64; 3]; 3] {
        let head = format!("{name} = float3x3(");
        let start = SOURCE.find(&head).unwrap_or_else(|| panic!("no {name} in the shader")) + head.len();
        let end = start + SOURCE[start..].find(')').expect("the constant is closed");
        let numbers: Vec<f64> = SOURCE[start..end]
            .split(',')
            .map(|n| n.trim().parse().unwrap_or_else(|_| panic!("{name}: {n:?} is not a number")))
            .collect();
        assert_eq!(numbers.len(), 9, "{name}");
        std::array::from_fn(|r| std::array::from_fn(|c| numbers[r * 3 + c]))
    }

    #[test]
    fn the_matrices_are_the_reference_ones() {
        let pairs = [
            ("p709_to_p2020", crate::hdr::P709_TO_P2020),
            ("p2020_to_p709", crate::hdr::P2020_TO_P709),
        ];
        for (name, reference) in pairs {
            let shader = matrix(name);
            for r in 0..3 {
                for c in 0..3 {
                    assert!((shader[r][c] - reference[r][c]).abs() < 1e-6, "{name} [{r}][{c}]");
                }
            }
        }
    }

    #[test]
    fn the_curve_and_the_knee_stand_as_the_standard_writes_them() {
        // SMPTE ST 2084's five constants, as fractions
        for expression in [
            "m1 = 2610.0 / 16384.0;",
            "m2 = 2523.0 / 4096.0 * 128.0;",
            "c1 = 3424.0 / 4096.0;",
            "c2 = 2413.0 / 4096.0 * 32.0;",
            "c3 = 2392.0 / 4096.0 * 32.0;",
        ] {
            assert!(SOURCE.contains(expression), "the shader lost {expression}");
        }
        // the knee is hdr.rs's
        let knee = format!("sdr_knee = {};", crate::hdr::SDR_KNEE);
        assert!(SOURCE.contains(&knee), "the shader's knee is not {knee}");
        // and the way down is taken by the code hdr.rs gives it
        assert_eq!(crate::hdr::Out::Sdr as u32, 2);
        assert!(SOURCE.contains("out_kind == 2") && SOURCE.contains("out_kind != 2"));
        assert_eq!(crate::hdr::Out::Pq as u32, 1);
    }
}

#[cfg(test)]
mod band_tests {
    use super::band;

    const WIDE: f32 = 16.0 / 9.0;

    #[test]
    fn centres_the_interface_on_a_wider_output() {
        assert_eq!(band(WIDE, 5120, 1440), Some((1280, 2560)));
        assert_eq!(band(WIDE, 3440, 1440), Some((440, 2560)));
    }

    #[test]
    fn leaves_an_output_no_wider_than_the_interface_alone() {
        assert_eq!(band(WIDE, 2560, 1440), None);
        assert_eq!(band(WIDE, 1920, 1440), None);
    }

    #[test]
    fn refuses_garbled_inputs() {
        assert_eq!(band(0.0, 5120, 1440), None);
        assert_eq!(band(f32::NAN, 5120, 1440), None);
        assert_eq!(band(WIDE, 0, 1440), None);
    }
}

#[cfg(test)]
mod placement_tests {
    use super::Placement;

    #[test]
    fn placements_are_texture_coordinates_and_screen_fractions() {
        assert!(Placement::WHOLE.is_whole(1920, 1080));
        // A source rectangle that is the whole texture is whole too.
        let all = Placement { source: Some([0, 0, 1920, 1080]), dest: Some([0.0, 0.0, 1.0, 1.0]) };
        assert!(all.is_whole(1920, 1080));
        // A dynamic resolution's 1280x720 of a 1920x1080 texture.
        let part = Placement { source: Some([0, 0, 1280, 720]), dest: None };
        assert!(!part.is_whole(1920, 1080));
        let uv = part.uv(1920, 1080);
        assert!((uv[2] - 2.0 / 3.0).abs() < 1e-6 && (uv[3] - 2.0 / 3.0).abs() < 1e-6, "{uv:?}");
        assert_eq!(&uv[4..], &[0.0, 0.0, 1.0, 1.0]);
        let placed = Placement { source: None, dest: Some([0.25, 0.0, 0.75, 1.0]) };
        assert_eq!(placed.uv(8, 8), [0.0, 0.0, 1.0, 1.0, 0.25, 0.0, 0.75, 1.0]);
    }
}
