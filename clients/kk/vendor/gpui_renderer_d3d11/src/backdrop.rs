//! Glass: reads what the window drew beneath it, and draws it bent, softened and lit.
//! Based on the backdrop primitive of vetro (MIT, github.com/tuttarealstep/vetro).

use std::slice;

use anyhow::{Context, Result};
use gpui::{GLASS_PARAMS, PaintBackdrop};
use windows::Win32::Graphics::{
    Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
    Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BLEND_ONE, D3D11_BOX,
        D3D11_RESOURCE_MISC_GENERATE_MIPS, D3D11_TEXTURE2D_DESC, ID3D11BlendState, ID3D11Buffer,
        ID3D11Device, ID3D11PixelShader, ID3D11SamplerState, ID3D11ShaderResourceView,
        ID3D11Texture2D, ID3D11VertexShader,
    },
};

use super::{
    DirectXRendererDevices, DirectXResources, ShaderModule, ShaderStage, create_blend_state_from,
    create_constant_buffer, create_fragment_shader, create_vertex_shader, shader_bytes,
    update_buffer,
};

/// Blurred copies, each half the size of the one before: 64 pixels become one in the last.
const LEVELS: u32 = 7;
/// How far around itself a glass looks, in device pixels: its reflections and its blur.
const REACH: i32 = 96;
/// Copies are cut to multiples of this, so a glass that moves or grows keeps using the same one.
const STEP: u32 = 256;
/// How many sizes of copies are kept.
const KEPT: usize = 12;

struct Pipeline {
    vertex: ID3D11VertexShader,
    pixel: ID3D11PixelShader,
    frame: ID3D11Buffer,
    params: ID3D11Buffer,
    blend: ID3D11BlendState,
}

/// What is under a glass, copied: a picture cannot be read and drawn on at the same time.
struct Snapshot {
    size: [u32; 2],
    texture: ID3D11Texture2D,
    view: ID3D11ShaderResourceView,
}

#[derive(Default)]
pub(super) struct BackdropRenderer {
    pipeline: Option<Pipeline>,
    /// The last one used is the last one here.
    snapshots: Vec<Snapshot>,
}

/// One side of what is copied: where it starts in the window, its length, the length of the copy,
/// and where it lies in the copy. Outside the window there is nothing, and a copy repeats its own
/// edge: so an edge of the window must be an edge of the copy.
fn cut(low: i32, high: i32, window: u32) -> (u32, u32, u32, u32) {
    let low = (low - REACH).max(0) as u32;
    let high = ((high + REACH).max(0) as u32).min(window);
    let length = high.saturating_sub(low);
    let copy = length.next_multiple_of(STEP).min(window);
    let at = if high == window { copy - length } else { 0 };
    (low, length, copy, at)
}

impl Pipeline {
    fn new(device: &ID3D11Device) -> Result<Self> {
        let bytes = |stage| shader_bytes(ShaderModule::Backdrop, stage);
        Ok(Self {
            vertex: create_vertex_shader(device, bytes(ShaderStage::Vertex)?)?,
            pixel: create_fragment_shader(device, bytes(ShaderStage::Fragment)?)?,
            frame: create_constant_buffer::<[f32; 12]>(device)?.context("glass frame")?,
            params: create_constant_buffer::<[f32; GLASS_PARAMS]>(device)?
                .context("glass params")?,
            blend: create_blend_state_from(device, D3D11_BLEND_ONE)?,
        })
    }
}

impl Snapshot {
    fn new(device: &ID3D11Device, size: [u32; 2], mut desc: D3D11_TEXTURE2D_DESC) -> Result<Self> {
        desc.Width = size[0];
        desc.Height = size[1];
        desc.MipLevels = LEVELS.min(size[0].max(size[1]).ilog2() + 1);
        desc.BindFlags = (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET).0 as u32;
        desc.MiscFlags = D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32;
        let (mut texture, mut view) = (None, None);
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture))? };
        let texture = texture.context("glass snapshot")?;
        unsafe { device.CreateShaderResourceView(&texture, None, Some(&mut view))? };
        Ok(Self {
            size,
            texture,
            view: view.context("glass snapshot view")?,
        })
    }
}

impl BackdropRenderer {
    pub(super) fn draw(
        &mut self,
        devices: &DirectXRendererDevices,
        resources: &DirectXResources,
        sampler: &Option<ID3D11SamplerState>,
        glass: &PaintBackdrop,
    ) -> Result<()> {
        let (device, context) = (&devices.device, &devices.device_context);
        let target = resources.render_target.as_ref().context("glass target")?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { target.GetDesc(&mut desc) };

        // Hidden, or scrolled away: nothing to draw.
        let shown = glass.bounds.intersect(&glass.content_mask.bounds);
        let edges = |low: f32, length: f32, window: u32| {
            [low.max(0.), (low + length).min(window as f32)]
        };
        let [left, right] = edges(shown.origin.x.0, shown.size.width.0, desc.Width);
        let [top, bottom] = edges(shown.origin.y.0, shown.size.height.0, desc.Height);
        if left >= right || top >= bottom {
            return Ok(());
        }

        let whole = &glass.bounds;
        let ends = |low: f32, length: f32| (low.floor() as i32, (low + length).ceil() as i32);
        let (x0, x1) = ends(whole.origin.x.0, whole.size.width.0);
        let (y0, y1) = ends(whole.origin.y.0, whole.size.height.0);
        let (x, width, copy_width, at_x) = cut(x0, x1, desc.Width);
        let (y, height, copy_height, at_y) = cut(y0, y1, desc.Height);

        let size = [copy_width, copy_height];
        let snapshot = match self.snapshots.iter().position(|kept| kept.size == size) {
            Some(n) => self.snapshots.remove(n),
            None => Snapshot::new(device, size, desc)?,
        };
        if self.snapshots.len() >= KEPT {
            self.snapshots.remove(0);
        }
        if self.pipeline.is_none() {
            self.pipeline = Some(Pipeline::new(device)?);
        }
        let pipeline = self.pipeline.as_ref().context("glass pipeline")?;

        let frame = [
            desc.Width as f32,
            desc.Height as f32,
            left,
            top,
            right,
            bottom,
            x as f32 - at_x as f32,
            y as f32 - at_y as f32,
            copy_width as f32,
            copy_height as f32,
            0.,
            0.,
        ];
        update_buffer(context, &pipeline.frame, &frame)?;
        update_buffer(context, &pipeline.params, &glass.params)?;
        let under = D3D11_BOX {
            left: x,
            top: y,
            front: 0,
            right: x + width,
            bottom: y + height,
            back: 1,
        };
        let constants = [Some(pipeline.frame.clone()), Some(pipeline.params.clone())];
        unsafe {
            context.OMSetRenderTargets(None, None);
            context.CopySubresourceRegion(
                &snapshot.texture,
                0,
                at_x,
                at_y,
                0,
                target,
                0,
                Some(&under),
            );
            context.GenerateMips(&snapshot.view);
            // Drawn in its turn, over everything before it: no depth to test or to write.
            let view = [resources.render_target_view.clone()];
            context.OMSetRenderTargets(Some(&view), None);
            context.OMSetBlendState(&pipeline.blend, None, u32::MAX);
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            context.VSSetShader(&pipeline.vertex, None);
            context.PSSetShader(&pipeline.pixel, None);
            context.VSSetConstantBuffers(2, Some(&constants[..1]));
            context.PSSetConstantBuffers(2, Some(&constants));
            context.PSSetShaderResources(0, Some(&[Some(snapshot.view.clone())]));
            context.PSSetSamplers(0, Some(slice::from_ref(sampler)));
            context.Draw(4, 0);
            context.PSSetShaderResources(0, Some(&[None]));
            context.OMSetRenderTargets(Some(&view), resources.depth_stencil_view.as_ref());
        }
        self.snapshots.push(snapshot);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edge_of_the_window_is_an_edge_of_the_copy() {
        // In the middle: a round size, with room on both sides.
        assert_eq!(cut(600, 700, 2560), (504, 292, 512, 0));
        // Against the left, then against the right.
        assert_eq!(cut(10, 60, 2560), (0, 156, 256, 0));
        assert_eq!(cut(2500, 2550, 2560), (2404, 156, 256, 100));
        // As wide as the window: exactly the window.
        assert_eq!(cut(0, 2560, 2560), (0, 2560, 2560, 0));
        // Partly outside.
        assert_eq!(cut(-50, 40, 2560), (0, 136, 256, 0));
    }
}
