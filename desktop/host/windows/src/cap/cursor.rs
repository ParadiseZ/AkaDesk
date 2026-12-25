use crate::cap::dxgi::GpuDeviceContext;
use windows::core::{s, Interface};
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11InputLayout, ID3D11PixelShader, ID3D11RenderTargetView, ID3D11Resource,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER,
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BUFFER_DESC,
    D3D11_CPU_ACCESS_WRITE, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_WRITE_DISCARD,
    D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
    D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_OUTDUPL_POINTER_SHAPE_INFO, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME,
};

const CURSOR_HLSL: &str = r#"
cbuffer CursorParams : register(b0) {
    int4 CursorRect;    // x, y, width, height in desktop pixels
    uint4 DesktopMode;  // desktop_w, desktop_h, mode (0=COLOR, 1=MONO/MASKED), _pad
};

Texture2D<float4> DesktopTex : register(t0);
Texture2D<float4> CursorTex  : register(t1);
Texture2D<float>  MaskTex    : register(t2);

struct VSOut {
    float4 pos : SV_Position;
    float2 localPos : TEXCOORD0;
};

VSOut VSMain(uint vid : SV_VertexID) {
    float2 uv = float2((vid & 1) ? 1.0 : 0.0, (vid & 2) ? 1.0 : 0.0);
    float2 px = float2(CursorRect.xy) + uv * float2(CursorRect.zw);
    float2 ndc = float2(
        (px.x / float(DesktopMode.x)) * 2.0 - 1.0,
        1.0 - (px.y / float(DesktopMode.y)) * 2.0
    );
    VSOut o;
    o.pos = float4(ndc, 0.0, 1.0);
    o.localPos = uv * float2(CursorRect.zw);
    return o;
}

float4 PSMain(VSOut i) : SV_Target {
    int2 dpos = int2(i.pos.xy);
    int2 cpos = int2(i.localPos);
    if (dpos.x < 0 || dpos.y < 0 || dpos.x >= int(DesktopMode.x) || dpos.y >= int(DesktopMode.y)) {
        discard;
    }
    if (cpos.x < 0 || cpos.y < 0 || cpos.x >= CursorRect.z || cpos.y >= CursorRect.w) {
        discard;
    }
    float4 dst = DesktopTex.Load(int3(dpos, 0));
    float4 src = CursorTex.Load(int3(cpos, 0));
    if (DesktopMode.z == 0) {
        float3 rgb = lerp(dst.rgb, src.rgb, src.a);
        return float4(rgb, 1.0);
    }
    uint op = uint(round(MaskTex.Load(int3(cpos, 0)) * 255.0));
    if (op == 1) {
        return float4(src.rgb, 1.0);
    }
    if (op == 2) {
        uint3 d8 = uint3(round(saturate(dst.rgb) * 255.0));
        uint3 s8 = uint3(round(saturate(src.rgb) * 255.0));
        return float4(float3(d8 ^ s8) / 255.0, 1.0);
    }
    return float4(dst.rgb, 1.0);
}
"#;

#[repr(C)]
#[derive(Clone, Copy)]
struct CursorConstants {
    cursor_rect: [i32; 4],
    desktop_mode: [u32; 4],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedCursorShape {
    pub width: u32,
    pub height: u32,
    /// BGRA pixels (straight alpha for Color; RGB value for Mono/MaskedColor).
    pub bgra: Vec<u8>,
    /// Per-pixel op for Mono/MaskedColor: 0 = transparent, 1 = replace, 2 = XOR invert.
    pub mask: Vec<u8>,
    /// 0 = Color (alpha blend), 1 = Mono/MaskedColor (mask-driven).
    pub mode: u32,
}

pub fn decode_cursor_shape(info: &DXGI_OUTDUPL_POINTER_SHAPE_INFO, raw: &[u8]) -> Result<DecodedCursorShape, String> {
    let width = info.Width;
    let pitch = info.Pitch as usize;
    if width == 0 || info.Height == 0 {
        return Err("Empty DXGI pointer shape".to_string());
    }
    match info.Type as i32 {
        x if x == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 => {
            let height = info.Height;
            let row_bytes = (width as usize) * 4;
            if pitch < row_bytes || raw.len() < pitch * (height as usize) {
                return Err("Truncated DXGI color cursor buffer".to_string());
            }
            let mut bgra = Vec::with_capacity(row_bytes * (height as usize));
            for y in 0..height as usize {
                let start = y * pitch;
                bgra.extend_from_slice(&raw[start..start + row_bytes]);
            }
            Ok(DecodedCursorShape {
                width,
                height,
                bgra,
                mask: vec![0u8; (width as usize) * (height as usize)],
                mode: 0,
            })
        }
        x if x == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 => {
            if info.Height % 2 != 0 {
                return Err("Monochrome DXGI cursor height must be even".to_string());
            }
            let height = info.Height / 2;
            let needed = pitch * (info.Height as usize);
            if raw.len() < needed {
                return Err("Truncated DXGI monochrome cursor buffer".to_string());
            }
            let count = (width as usize) * (height as usize);
            let mut bgra = vec![0u8; count * 4];
            let mut mask = vec![0u8; count];
            for y in 0..height as usize {
                let and_row = &raw[y * pitch..(y + 1) * pitch];
                let xor_row = &raw[(y + height as usize) * pitch..(y + height as usize + 1) * pitch];
                for x in 0..width as usize {
                    let byte_idx = x / 8;
                    let bit = 0x80u8 >> (x % 8);
                    let and_bit = (and_row.get(byte_idx).copied().unwrap_or(0xFF) & bit) != 0;
                    let xor_bit = (xor_row.get(byte_idx).copied().unwrap_or(0) & bit) != 0;
                    let idx = y * (width as usize) + x;
                    let off = idx * 4;
                    match (and_bit, xor_bit) {
                        (false, false) => {
                            // Opaque black
                            bgra[off..off + 4].copy_from_slice(&[0, 0, 0, 255]);
                            mask[idx] = 1;
                        }
                        (false, true) => {
                            // Opaque white
                            bgra[off..off + 4].copy_from_slice(&[255, 255, 255, 255]);
                            mask[idx] = 1;
                        }
                        (true, false) => {
                            // Transparent
                            mask[idx] = 0;
                        }
                        (true, true) => {
                            // XOR invert desktop pixel
                            bgra[off..off + 4].copy_from_slice(&[255, 255, 255, 255]);
                            mask[idx] = 2;
                        }
                    }
                }
            }
            Ok(DecodedCursorShape {
                width,
                height,
                bgra,
                mask,
                mode: 1,
            })
        }
        x if x == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 => {
            let height = info.Height;
            let row_bytes = (width as usize) * 4;
            if pitch < row_bytes || raw.len() < pitch * (height as usize) {
                return Err("Truncated DXGI masked color cursor buffer".to_string());
            }
            let count = (width as usize) * (height as usize);
            let mut bgra = vec![0u8; count * 4];
            let mut mask = vec![0u8; count];
            for y in 0..height as usize {
                let row = &raw[y * pitch..y * pitch + row_bytes];
                for x in 0..width as usize {
                    let src_off = x * 4;
                    let idx = y * (width as usize) + x;
                    let dst_off = idx * 4;
                    let m = row[src_off + 3];
                    bgra[dst_off] = row[src_off];
                    bgra[dst_off + 1] = row[src_off + 1];
                    bgra[dst_off + 2] = row[src_off + 2];
                    bgra[dst_off + 3] = 255;
                    mask[idx] = if m == 0 { 1 } else { 2 };
                }
            }
            Ok(DecodedCursorShape {
                width,
                height,
                bgra,
                mask,
                mode: 1,
            })
        }
        other => Err(format!("Unsupported DXGI pointer shape type: {other}")),
    }
}

pub struct D3D11CursorCompositor {
    gpu: GpuDeviceContext,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    constants: ID3D11Buffer,
    cursor_shape: Option<DecodedCursorShape>,
    cursor_tex_srv: Option<ID3D11ShaderResourceView>,
    mask_tex_srv: Option<ID3D11ShaderResourceView>,
    desktop_srv_cache: Option<(ID3D11Texture2D, ID3D11ShaderResourceView)>,
    composited_tex: Option<(ID3D11Texture2D, ID3D11RenderTargetView)>,
    pub visible: bool,
    pub x: i32,
    pub y: i32,
    pub shape_version: u64,
    last_composite_key: Option<(bool, i32, i32, u64)>,
}

impl D3D11CursorCompositor {
    pub fn new(gpu: GpuDeviceContext) -> Result<Self, String> {
        let vs_blob = compile_shader("VSMain", s!("vs_4_0"))?;
        let ps_blob = compile_shader("PSMain", s!("ps_4_0"))?;

        let mut vs: Option<ID3D11VertexShader> = None;
        let mut ps: Option<ID3D11PixelShader> = None;
        unsafe {
            let vs_bytes = std::slice::from_raw_parts(
                vs_blob.GetBufferPointer() as *const u8,
                vs_blob.GetBufferSize(),
            );
            gpu.device
                .CreateVertexShader(vs_bytes, None, Some(&mut vs))
                .map_err(|e| format!("CreateVertexShader cursor: {e}"))?;

            let ps_bytes = std::slice::from_raw_parts(
                ps_blob.GetBufferPointer() as *const u8,
                ps_blob.GetBufferSize(),
            );
            gpu.device
                .CreatePixelShader(ps_bytes, None, Some(&mut ps))
                .map_err(|e| format!("CreatePixelShader cursor: {e}"))?;
        }

        let cb_desc = D3D11_BUFFER_DESC {
            ByteWidth: std::mem::size_of::<CursorConstants>() as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut constants: Option<ID3D11Buffer> = None;
        unsafe { gpu.device.CreateBuffer(&cb_desc, None, Some(&mut constants)) }
            .map_err(|e| format!("CreateBuffer cursor constants: {e}"))?;

        Ok(Self {
            gpu,
            vs: vs.ok_or("null cursor VS")?,
            ps: ps.ok_or("null cursor PS")?,
            constants: constants.ok_or("null cursor CB")?,
            cursor_shape: None,
            cursor_tex_srv: None,
            mask_tex_srv: None,
            desktop_srv_cache: None,
            composited_tex: None,
            visible: false,
            x: 0,
            y: 0,
            shape_version: 0,
            last_composite_key: None,
        })
    }

    pub fn update_position(&mut self, visible: bool, x: i32, y: i32) {
        self.visible = visible;
        self.x = x;
        self.y = y;
    }

    pub fn update_shape(&mut self, shape: DecodedCursorShape) -> Result<(), String> {
        let color_desc = D3D11_TEXTURE2D_DESC {
            Width: shape.width,
            Height: shape.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let color_init = D3D11_SUBRESOURCE_DATA {
            pSysMem: shape.bgra.as_ptr() as *const _,
            SysMemPitch: shape.width * 4,
            SysMemSlicePitch: 0,
        };
        let mut color_tex = None;
        unsafe {
            self.gpu
                .device
                .CreateTexture2D(&color_desc, Some(&color_init), Some(&mut color_tex))
        }
        .map_err(|e| format!("CreateTexture2D cursor color: {e}"))?;
        let color_tex = color_tex.ok_or("null cursor color texture")?;
        let mut color_srv = None;
        unsafe {
            self.gpu
                .device
                .CreateShaderResourceView(&color_tex, None, Some(&mut color_srv))
        }
        .map_err(|e| format!("CreateSRV cursor color: {e}"))?;

        let mask_desc = D3D11_TEXTURE2D_DESC {
            Width: shape.width,
            Height: shape.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mask_init = D3D11_SUBRESOURCE_DATA {
            pSysMem: shape.mask.as_ptr() as *const _,
            SysMemPitch: shape.width,
            SysMemSlicePitch: 0,
        };
        let mut mask_tex = None;
        unsafe {
            self.gpu
                .device
                .CreateTexture2D(&mask_desc, Some(&mask_init), Some(&mut mask_tex))
        }
        .map_err(|e| format!("CreateTexture2D cursor mask: {e}"))?;
        let mask_tex = mask_tex.ok_or("null cursor mask texture")?;
        let mut mask_srv = None;
        unsafe {
            self.gpu
                .device
                .CreateShaderResourceView(&mask_tex, None, Some(&mut mask_srv))
        }
        .map_err(|e| format!("CreateSRV cursor mask: {e}"))?;

        self.cursor_shape = Some(shape);
        self.cursor_tex_srv = color_srv;
        self.mask_tex_srv = mask_srv;
        self.shape_version = self.shape_version.wrapping_add(1);
        Ok(())
    }

    pub fn cursor_changed_since_last_composite(&self) -> bool {
        self.last_composite_key != Some((self.visible, self.x, self.y, self.shape_version))
    }

    /// Returns a GPU texture with the hardware cursor composited on top (zero CPU readback).
    pub fn composite(
        &mut self,
        desktop_tex: &ID3D11Texture2D,
        width: u32,
        height: u32,
    ) -> Result<ID3D11Texture2D, String> {
        self.last_composite_key = Some((self.visible, self.x, self.y, self.shape_version));
        let Some(shape) = self.cursor_shape.as_ref().filter(|_| self.visible) else {
            return Ok(desktop_tex.clone());
        };
        let (Some(cursor_srv), Some(mask_srv)) = (self.cursor_tex_srv.as_ref(), self.mask_tex_srv.as_ref()) else {
            return Ok(desktop_tex.clone());
        };

        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { desktop_tex.GetDesc(&mut src_desc) };

        let needs_comp = match &self.composited_tex {
            Some((tex, _)) => {
                let mut d = D3D11_TEXTURE2D_DESC::default();
                unsafe { tex.GetDesc(&mut d) };
                d.Width != width || d.Height != height || d.Format != src_desc.Format
            }
            None => true,
        };
        if needs_comp {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: src_desc.Format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex = None;
            unsafe { self.gpu.device.CreateTexture2D(&desc, None, Some(&mut tex)) }
                .map_err(|e| format!("CreateTexture2D composited BGRA: {e}"))?;
            let tex = tex.ok_or("null composited texture")?;
            let mut rtv = None;
            unsafe {
                self.gpu
                    .device
                    .CreateRenderTargetView(&tex, None, Some(&mut rtv))
            }
            .map_err(|e| format!("CreateRTV composited BGRA: {e}"))?;
            let rtv = rtv.ok_or("null composited RTV")?;
            self.composited_tex = Some((tex, rtv));
        }

        let reuse_srv = self
            .desktop_srv_cache
            .as_ref()
            .is_some_and(|(cached, _)| cached.as_raw() == desktop_tex.as_raw());
        if !reuse_srv {
            let mut srv = None;
            unsafe {
                self.gpu
                    .device
                    .CreateShaderResourceView(desktop_tex, None, Some(&mut srv))
            }
            .map_err(|e| format!("CreateSRV clean desktop: {e}"))?;
            self.desktop_srv_cache = Some((desktop_tex.clone(), srv.ok_or("null desktop SRV")?));
        }

        let (comp_tex, comp_rtv) = self.composited_tex.as_ref().unwrap();
        let (_, desktop_srv) = self.desktop_srv_cache.as_ref().unwrap();

        let params = CursorConstants {
            cursor_rect: [self.x, self.y, shape.width as i32, shape.height as i32],
            desktop_mode: [width, height, shape.mode, 0],
        };
        unsafe {
            let dst_res: ID3D11Resource = comp_tex.cast().unwrap();
            let src_res: ID3D11Resource = desktop_tex.cast().unwrap();
            self.gpu.context.CopyResource(&dst_res, &src_res);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.gpu
                .context
                .Map(&self.constants, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                .map_err(|e| format!("Map cursor CB: {e}"))?;
            std::ptr::copy_nonoverlapping(&params, mapped.pData as *mut CursorConstants, 1);
            self.gpu.context.Unmap(&self.constants, 0);

            let viewport = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: width as f32,
                Height: height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            self.gpu.context.RSSetViewports(Some(&[viewport]));
            let rtvs = [Some(comp_rtv.clone())];
            self.gpu.context.OMSetRenderTargets(Some(&rtvs), None);
            self.gpu.context.IASetInputLayout(None::<&ID3D11InputLayout>);
            self.gpu
                .context
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            self.gpu.context.VSSetShader(&self.vs, None);
            let cbs = [Some(self.constants.clone())];
            self.gpu.context.VSSetConstantBuffers(0, Some(&cbs));
            self.gpu.context.PSSetShader(&self.ps, None);
            self.gpu.context.PSSetConstantBuffers(0, Some(&cbs));
            let srvs = [
                Some(desktop_srv.clone()),
                Some(cursor_srv.clone()),
                Some(mask_srv.clone()),
            ];
            self.gpu.context.PSSetShaderResources(0, Some(&srvs));
            self.gpu.context.OMSetBlendState(None, None, 0xFFFF_FFFF);
            self.gpu.context.Draw(4, 0);

            // Unbind SRVs/RTVs so D3D11 Video Processor / CopyResource have zero hazard warnings.
            let null_srvs: [Option<ID3D11ShaderResourceView>; 3] = [None, None, None];
            self.gpu.context.PSSetShaderResources(0, Some(&null_srvs));
            let null_rtvs: [Option<ID3D11RenderTargetView>; 1] = [None];
            self.gpu.context.OMSetRenderTargets(Some(&null_rtvs), None);
        }

        Ok(comp_tex.clone())
    }
}

fn compile_shader(entry: &str, target: windows::core::PCSTR) -> Result<ID3DBlob, String> {
    let entry_c = std::ffi::CString::new(entry).map_err(|_| "invalid shader entry")?;
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    let result = unsafe {
        D3DCompile(
            CURSOR_HLSL.as_ptr() as *const _,
            CURSOR_HLSL.len(),
            None,
            None,
            None,
            windows::core::PCSTR(entry_c.as_ptr() as *const u8),
            target,
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(err) = result {
        let msg = errors
            .map(|b| unsafe {
                String::from_utf8_lossy(std::slice::from_raw_parts(
                    b.GetBufferPointer() as *const u8,
                    b.GetBufferSize(),
                ))
                .into_owned()
            })
            .unwrap_or_default();
        return Err(format!("D3DCompile {entry} failed: {err}: {msg}"));
    }
    code.ok_or_else(|| format!("D3DCompile {entry} returned null blob"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cap::dxgi::create_bgra_test_texture;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_USAGE_STAGING,
    };

    #[test]
    fn decodes_monochrome_and_masked_color_cursor_shapes() {
        // 2x2 monochrome cursor (Height = 4: 2 AND rows + 2 XOR rows)
        // Row 0: AND=00, XOR=01 -> (0,0)=black opaque, (1,0)=white opaque
        // Row 1: AND=11, XOR=01 -> (0,1)=transparent, (1,1)=XOR invert
        let mono_info = DXGI_OUTDUPL_POINTER_SHAPE_INFO {
            Type: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32,
            Width: 2,
            Height: 4,
            Pitch: 1,
            HotSpot: Default::default(),
        };
        let mono_raw = [0b0000_0000u8, 0b1100_0000, 0b0100_0000, 0b0100_0000];
        let decoded = decode_cursor_shape(&mono_info, &mono_raw).unwrap();
        assert_eq!(decoded.width, 2);
        assert_eq!(decoded.height, 2);
        assert_eq!(decoded.mask, vec![1, 1, 0, 2]);
        assert_eq!(&decoded.bgra[0..4], &[0, 0, 0, 255]);
        assert_eq!(&decoded.bgra[4..8], &[255, 255, 255, 255]);

        let masked_info = DXGI_OUTDUPL_POINTER_SHAPE_INFO {
            Type: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32,
            Width: 2,
            Height: 1,
            Pitch: 8,
            HotSpot: Default::default(),
        };
        let masked_raw = [10, 20, 30, 0, 255, 0, 0, 0xFF];
        let masked = decode_cursor_shape(&masked_info, &masked_raw).unwrap();
        assert_eq!(masked.mask, vec![1, 2]);
    }

    #[test]
    fn gpu_cursor_compositor_blends_color_and_inverts_xor_pixels() {
        let _com = crate::encode::mf::ComApartment::mta().unwrap();
        let gpu = GpuDeviceContext::for_hardware_adapter().unwrap();
        let desktop = create_bgra_test_texture(&gpu, 64, 64).unwrap();
        let mut compositor = D3D11CursorCompositor::new(gpu.clone()).unwrap();

        // Draw a 2x1 cursor at (10, 10): pixel 0 = opaque red (replace), pixel 1 = XOR white (invert).
        compositor.update_shape(DecodedCursorShape {
            width: 2,
            height: 1,
            bgra: vec![0, 0, 255, 255, 255, 255, 255, 255],
            mask: vec![1, 2],
            mode: 1,
        }).unwrap();
        compositor.update_position(true, 10, 10);
        let composited = compositor.composite(&desktop, 64, 64).unwrap();

        // Read back 2x1 pixels via a staging texture to verify exact GPU shader output.
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: 64,
            Height: 64,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging = None;
        unsafe { gpu.device.CreateTexture2D(&staging_desc, None, Some(&mut staging)) }.unwrap();
        let staging = staging.unwrap();
        unsafe {
            let dst: ID3D11Resource = staging.cast().unwrap();
            let src: ID3D11Resource = composited.cast().unwrap();
            gpu.context.CopyResource(&dst, &src);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            gpu.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).unwrap();
            let row = std::slice::from_raw_parts(
                (mapped.pData as *const u8).add(10 * mapped.RowPitch as usize),
                64 * 4,
            );
            // (10,10) replaced with opaque red (BGRA = 0,0,255,255)
            assert_eq!(&row[10 * 4..10 * 4 + 3], &[0, 0, 255]);
            // (11,10) original test pattern is (11,10,21) -> inverted (244,245,234)
            assert_eq!(&row[11 * 4..11 * 4 + 3], &[244, 245, 234]);
            gpu.context.Unmap(&staging, 0);
        }
    }
}
