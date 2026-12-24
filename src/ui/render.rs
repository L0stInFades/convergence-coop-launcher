//! Direct3D 11 device, the render passes, and the Direct2D canvas on top.

use std::{path::PathBuf, thread};

use windows::{
    Win32::{
        Foundation::{DXGI_STATUS_OCCLUDED, HMODULE, HWND},
        Graphics::{
            Direct2D::{
                Common::{D2D1_ALPHA_MODE_IGNORE, D2D1_PIXEL_FORMAT},
                D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
                D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1CreateFactory,
                ID2D1Bitmap1, ID2D1DeviceContext, ID2D1Factory1,
            },
            Direct3D::{
                D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
                D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
            },
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
    },
    core::{Interface, Result},
};

use super::art::Atlas;

/// Mirrors `cbuffer Frame` in shaders.hlsl.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Frame {
    pub size: [f32; 2],
    pub scale: f32,
    pub time: f32,
    pub cell_a: [f32; 4],
    pub cell_b: [f32; 4],
    pub band: [f32; 4],
    pub panel: [f32; 4],
    pub sway: [f32; 2],
    pub blend: f32,
    pub art: f32,
    pub reveal: f32,
    pub surge: f32,
    pub progress: f32,
    pub track: f32,
    pub fault: f32,
    pub flash: f32,
    pub band_on: f32,
    pub panel_on: f32,
    pub flow: f32,
    pub nodes: f32,
    pub unused: [f32; 2],
}

const _: () = assert!(size_of::<Frame>().is_multiple_of(16));

const MOTES: u32 = 150;
const LEVELS: usize = 5;

struct Surface {
    target: ID3D11RenderTargetView,
    source: ID3D11ShaderResourceView,
    width: u32,
    height: u32,
}

struct Targets {
    back: ID3D11RenderTargetView,
    canvas: ID2D1Bitmap1,
    scene: Surface,
    down: Vec<Surface>,
    up: Vec<Surface>,
    width: u32,
    height: u32,
}

struct Shaders {
    full: ID3D11VertexShader,
    mote: ID3D11VertexShader,
    scene: ID3D11PixelShader,
    motes: ID3D11PixelShader,
    down: ID3D11PixelShader,
    up: ID3D11PixelShader,
    last: ID3D11PixelShader,
}

/// The title animation, on the GPU.
pub struct Title {
    view: ID3D11ShaderResourceView,
    columns: u32,
    rows: u32,
}

// Created on a loader thread, then handed over. D3D11 resources are free-threaded.
unsafe impl Send for Title {}

impl Title {
    /// Atlas rectangles of the frames around `time`, and the blend between them.
    pub fn cells(&self, time: f32) -> ([f32; 4], [f32; 4], f32) {
        // The mod plays it at 30 fps; half speed, interpolated, sits calmer
        // behind a menu.
        let at = time * 15.0;
        let count = self.columns * self.rows;
        let cell = |index: u32| {
            let (w, h) = (1.0 / self.columns as f32, 1.0 / self.rows as f32);
            let index = index % count;
            [(index % self.columns) as f32 * w, (index / self.columns) as f32 * h, w, h]
        };
        (cell(at as u32), cell(at as u32 + 1), at.fract())
    }
}

struct Shared(ID3D11Device);
unsafe impl Send for Shared {}

pub struct Gpu {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    swap: IDXGISwapChain1,
    pub canvas: ID2D1DeviceContext,
    shaders: Shaders,
    constants: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    additive: ID3D11BlendState,
    targets: Option<Targets>,
    pub title: Option<Title>,
    interval: u32,
}

/// Fills an out-parameter that is only null when the call failed.
macro_rules! made {
    ($call:expr) => {{
        let mut out = None;
        $call(&mut out).map(|()| out.expect("created"))
    }};
}

impl Gpu {
    /// `refresh` is the display's rate; frames are paced down to about 60 Hz.
    pub fn new(window: HWND, refresh: u32) -> Result<Self> {
        unsafe {
            let open = |kind| {
                let (mut device, mut context) = (None, None);
                D3D11CreateDevice(
                    None,
                    kind,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&[D3D_FEATURE_LEVEL_11_0]),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
                .map(|()| (device.expect("device"), context.expect("context")))
            };
            // The software rasteriser keeps the launcher usable on a broken driver.
            let (device, context) = open(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| open(D3D_DRIVER_TYPE_WARP))?;

            let dxgi: IDXGIDevice1 = device.cast()?;
            dxgi.SetMaximumFrameLatency(1)?;
            let factory: IDXGIFactory2 = dxgi.GetAdapter()?.GetParent()?;
            let swap = factory.CreateSwapChainForHwnd(
                &device,
                window,
                &DXGI_SWAP_CHAIN_DESC1 {
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: 2,
                    Scaling: DXGI_SCALING_STRETCH,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                    AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                    ..Default::default()
                },
                None,
                None,
            )?;
            factory.MakeWindowAssociation(window, DXGI_MWA_NO_WINDOW_CHANGES)?;

            let drawing: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let canvas =
                drawing.CreateDevice(&dxgi)?.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;

            macro_rules! code {
                ($name:literal) => {
                    include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".cso"))
                };
            }
            let vertex = |code: &[u8]| made!(|out| device.CreateVertexShader(code, None, Some(out)));
            let pixel = |code: &[u8]| made!(|out| device.CreatePixelShader(code, None, Some(out)));
            let shaders = Shaders {
                full: vertex(code!("vs_full"))?,
                mote: vertex(code!("vs_mote"))?,
                scene: pixel(code!("ps_scene"))?,
                motes: pixel(code!("ps_mote"))?,
                down: pixel(code!("ps_down"))?,
                up: pixel(code!("ps_up"))?,
                last: pixel(code!("ps_final"))?,
            };

            let constants = D3D11_BUFFER_DESC {
                ByteWidth: size_of::<Frame>() as u32,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            let sampler = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            let mut additive = D3D11_BLEND_DESC::default();
            additive.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_ONE,
                DestBlend: D3D11_BLEND_ONE,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ZERO,
                DestBlendAlpha: D3D11_BLEND_ONE,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            Ok(Self {
                constants: made!(|out| device.CreateBuffer(&constants, None, Some(out)))?,
                sampler: made!(|out| device.CreateSamplerState(&sampler, Some(out)))?,
                additive: made!(|out| device.CreateBlendState(&additive, Some(out)))?,
                device,
                context,
                swap,
                canvas,
                shaders,
                targets: None,
                title: None,
                interval: ((refresh + 30) / 60).clamp(1, 4),
            })
        }
    }

    /// Reads and uploads the title art without blocking the window.
    pub fn load_title(&self, root: PathBuf, done: impl FnOnce(Option<Title>) + Send + 'static) {
        let device = Shared(self.device.clone());
        thread::spawn(move || {
            let device = device;
            done(Atlas::load(&root).and_then(|atlas| upload(&device.0, &atlas).ok()));
        });
    }

    pub fn resize(&mut self, width: u32, height: u32, scale: f32) -> Result<()> {
        if self.targets.as_ref().is_some_and(|t| (t.width, t.height) == (width, height)) {
            return Ok(());
        }
        unsafe {
            self.canvas.SetTarget(None);
            if self.targets.take().is_some() {
                self.context.ClearState();
                self.context.Flush();
            }
            self.swap.ResizeBuffers(0, width, height, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?;
            let texture: ID3D11Texture2D = self.swap.GetBuffer(0)?;
            let surface: IDXGISurface = self.swap.GetBuffer(0)?;
            let dpi = 96.0 * scale;
            let canvas = self.canvas.CreateBitmapFromDxgiSurface(
                &surface,
                Some(&D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_IGNORE,
                    },
                    dpiX: dpi,
                    dpiY: dpi,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                    ..Default::default()
                }),
            )?;
            self.canvas.SetDpi(dpi, dpi);
            let level = |i: usize| self.surface(DXGI_FORMAT_R11G11B10_FLOAT, width >> i, height >> i);
            self.targets = Some(Targets {
                back: made!(|out| self.device.CreateRenderTargetView(&texture, None, Some(out)))?,
                canvas,
                scene: self.surface(DXGI_FORMAT_R16G16B16A16_FLOAT, width, height)?,
                down: (1..=LEVELS).map(level).collect::<Result<_>>()?,
                up: (1..LEVELS).map(level).collect::<Result<_>>()?,
                width,
                height,
            });
        }
        Ok(())
    }

    fn surface(&self, format: DXGI_FORMAT, width: u32, height: u32) -> Result<Surface> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width.max(1),
            Height: height.max(1),
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
            ..Default::default()
        };
        unsafe {
            let texture = made!(|out| self.device.CreateTexture2D(&desc, None, Some(out)))?;
            Ok(Surface {
                target: made!(|out| self.device.CreateRenderTargetView(&texture, None, Some(out)))?,
                source: made!(|out| self.device.CreateShaderResourceView(&texture, None, Some(out)))?,
                width: desc.Width,
                height: desc.Height,
            })
        }
    }

    /// Renders everything below the text into the back buffer.
    pub fn scene(&self, frame: &Frame) {
        let Some(targets) = &self.targets else { return };
        let (cx, shaders) = (&self.context, &self.shaders);
        let pass = |shader: &ID3D11PixelShader,
                    sources: [Option<&ID3D11ShaderResourceView>; 3],
                    target: &ID3D11RenderTargetView,
                    width: u32,
                    height: u32| unsafe {
            // Unbind first: a surface cannot be read and drawn to at once.
            cx.PSSetShaderResources(0, Some(&[None, None, None]));
            cx.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
            cx.PSSetShaderResources(0, Some(&sources.map(|source| source.cloned())));
            cx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                Width: width as f32,
                Height: height as f32,
                MaxDepth: 1.0,
                ..Default::default()
            }]));
            cx.PSSetShader(shader, None);
            cx.DrawInstanced(3, 1, 0, 0);
        };
        unsafe {
            cx.UpdateSubresource(&self.constants, 0, None, (&raw const *frame).cast(), 0, 0);
            let constants = [Some(self.constants.clone())];
            cx.VSSetConstantBuffers(0, Some(&constants));
            cx.PSSetConstantBuffers(0, Some(&constants));
            cx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            cx.OMSetBlendState(None, None, u32::MAX);
            cx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            cx.VSSetShader(&shaders.full, None);

            let scene = &targets.scene;
            let title = self.title.as_ref().map(|title| &title.view);
            pass(&shaders.scene, [title, None, None], &scene.target, scene.width, scene.height);

            cx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            cx.VSSetShader(&shaders.mote, None);
            cx.PSSetShader(&shaders.motes, None);
            cx.OMSetBlendState(&self.additive, None, u32::MAX);
            cx.DrawInstanced(4, MOTES, 0, 0);

            cx.OMSetBlendState(None, None, u32::MAX);
            cx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            cx.VSSetShader(&shaders.full, None);
            let mut source = &scene.source;
            for level in &targets.down {
                pass(&shaders.down, [Some(source), None, None], &level.target, level.width, level.height);
                source = &level.source;
            }
            for (level, own) in targets.up.iter().zip(&targets.down).rev() {
                let sources = [Some(source), Some(&own.source), None];
                pass(&shaders.up, sources, &level.target, level.width, level.height);
                source = &level.source;
            }
            let widest = targets.up.last().map(|level| &level.source);
            let sources = [Some(&scene.source), Some(source), widest];
            pass(&shaders.last, sources, &targets.back, targets.width, targets.height);
            cx.PSSetShaderResources(0, Some(&[None, None, None]));
            cx.OMSetRenderTargets(None, None);
        }
    }

    /// Draws on top of the scene. An error means the device is gone.
    pub fn overlay(&self, draw: impl FnOnce()) -> Result<()> {
        let Some(targets) = &self.targets else { return Ok(()) };
        unsafe {
            self.canvas.SetTarget(&targets.canvas);
            self.canvas.BeginDraw();
            draw();
            let result = self.canvas.EndDraw(None, None);
            self.canvas.SetTarget(None);
            result
        }
    }

    /// Returns whether the frame could be seen.
    pub fn present(&self) -> Result<bool> {
        let status = unsafe { self.swap.Present(self.interval, DXGI_PRESENT(0)) };
        status.ok()?;
        Ok(status != DXGI_STATUS_OCCLUDED)
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // The window can only take a new swap chain once this one is really gone.
        self.targets = None;
        self.title = None;
        unsafe {
            self.canvas.SetTarget(None);
            self.context.ClearState();
            self.context.Flush();
        }
    }
}

fn upload(device: &ID3D11Device, atlas: &Atlas) -> Result<Title> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: atlas.width,
        Height: atlas.height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT(atlas.format),
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_IMMUTABLE,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        ..Default::default()
    };
    let data = D3D11_SUBRESOURCE_DATA {
        pSysMem: atlas.pixels().as_ptr().cast(),
        SysMemPitch: atlas.row_bytes(),
        ..Default::default()
    };
    let (columns, rows) = atlas.grid();
    unsafe {
        let texture = made!(|out| device.CreateTexture2D(&desc, Some(&data), Some(out)))?;
        let view = made!(|out| device.CreateShaderResourceView(&texture, None, Some(out)))?;
        Ok(Title { view, columns, rows })
    }
}
