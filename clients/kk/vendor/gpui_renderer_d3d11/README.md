# gpui_renderer_d3d11 0.3.0, with glass

From <https://crates.io/crates/gpui_renderer_d3d11/0.3.0> (Apache-2.0). Three changes.

## The interface above the video

- `src/underlay.rs` : Windows composes, from the bottom: opaque black, the light of the film, the video of mpv, a softened copy of it under each glass, then the interface. HDR stays HDR.
- `src/directx_renderer.rs` : gives it a place under the interface. When the video leaves, the picture that covers it is shown first: no black in between.

To remove once GPUI has native views on Windows, as it does on macOS.

## The pictures

`src/shaders.hlsl` : a picture is only read inside its own place in the atlas. Drawn larger than it is, it took the edge of its neighbour: a line one pixel wide along its side.

## The glass

- `src/glass.wgsl` : what glass looks like. The formulas are those of [Glassloom](https://github.com/cloakyard/glassloom) 0.2.0, measured on Apple's own.
- `src/backdrop.rs` : copies what is under the glass, blurs it, draws. Based on [vetro](https://github.com/tuttarealstep/vetro).
- `build.rs` : compiles the glass with the rest, so nothing is compiled when KK starts (vetro does it at the first glass: 1 to 4 s).
- `src/directx_renderer.rs`, `src/shaders.hlsl` : call it, and keep the opaque rectangles painted above a glass out of it.

## Licences of the glass

MIT, for both: `LICENSE-GLASS`.
