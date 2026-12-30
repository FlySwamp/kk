# gpui 0.3.0, with glass

From <https://crates.io/crates/gpui/0.3.0> (Apache-2.0), without its examples and tests. What is added, from the patch of [vetro](https://github.com/tuttarealstep/vetro) (MIT):

- `src/scene.rs` : `PaintBackdrop`, a thing to paint that reads what was painted before it. What comes before is finished first, what comes after is kept apart;
- `src/window.rs` : `Window::paint_backdrop`, and `Window::element_opacity` made public;
- `src/bounds_tree.rs` : `max_order` ;
- `src/scene.rs`, `src/window.rs` : `Underlay`, a video under the interface, its light and the glasses above it.

GPUI cannot draw glass by itself. The drawing is in `../gpui_renderer_d3d11`. To remove once GPUI can run a shader of the application.
