//! The headset's frames shown in its OpenXR session: the decoded picture
//! drawn into each eye's swapchain image, half each, and the eyes handed to
//! the compositor at the views the picture was drawn for, so it reprojects
//! the picture to where the eyes are at display time.

use viso_gpu::{GpuBackend, TextureDesc, TextureFormat, TextureId};
use viso_render::{ImageDraw, Primitive, Rect, Renderer};
use viso_xr::{Xr, XrBackend, XrFrame, eye_camera};

use crate::client::RemoteFrame;
use crate::wire::View;

/// The picture shown: its texture, its size, whether the backend converted
/// it from planes (and so writes the next into it too).
#[derive(Debug, Clone, Copy)]
struct Shown {
    texture: TextureId,
    size: [u32; 2],
    planes: bool,
}

/// Draws remote frames into a session's eyes.
pub struct Presenter {
    renderer: Renderer,
    shown: Option<Shown>,
    /// The views the shown picture was drawn for.
    views: [View; 2],
    rgba: Vec<u8>,
    /// The near plane the eyes' cameras are made with.
    near: f32,
}

impl Presenter {
    pub fn new<G: XrBackend>(gpu: &mut G, xr: &Xr<G>) -> Presenter {
        Presenter {
            renderer: Renderer::new(gpu, xr.format()),
            shown: None,
            views: [View::default(); 2],
            rgba: Vec::new(),
            near: 0.05,
        }
    }

    /// Shows `remote` (or, for `None`, the last picture again) in `frame`'s
    /// eyes, and sets each eye to the view it was drawn for. Nothing is
    /// drawn before the first picture: the eyes keep their own views.
    pub fn present<G: XrBackend>(
        &mut self,
        gpu: &mut G,
        frame: &mut XrFrame,
        remote: Option<&RemoteFrame<'_>>,
    ) {
        if let Some(r) = remote {
            self.upload(gpu, r);
            self.views = r.views;
        }
        let Some(shown) = self.shown else {
            return;
        };
        for (k, eye) in frame.eyes.iter_mut().enumerate().take(2) {
            let [w, h] = eye.size;
            self.renderer.set_surface_size([w as f32, h as f32], 1.0);
            let mut image = ImageDraw::new(Rect::new(0.0, 0.0, w as f32, h as f32), shown.texture);
            image.uv = Rect::new(k as f32 * 0.5, 0.0, 0.5, 1.0);
            self.renderer.upload(gpu, &[Primitive::Image(image)]);
            self.renderer.render_to_texture(
                gpu,
                eye.target,
                [0.0, 0.0, 0.0, 1.0],
                [w as f32, h as f32],
            );
            let view = self.views[k];
            eye.pose = view.pose;
            eye.fov = view.fov;
            eye.camera = eye_camera(view.pose, view.fov, self.near);
            // The picture holds no depth to reproject by.
            eye.depth_drawn = false;
        }
    }

    /// Writes the picture into the texture shown: converted from its planes
    /// on the GPU where the backend does, else from RGBA rows.
    fn upload<G: XrBackend>(&mut self, gpu: &mut G, r: &RemoteFrame<'_>) {
        let size = [r.picture.width, r.picture.height];
        let same = self.shown.filter(|s| s.size == size);
        let into = same.filter(|s| s.planes).map(|s| s.texture);
        if let Some(texture) = gpu.write_nv12(into, &r.picture) {
            if Some(texture) == into {
                self.renderer.texture_rewritten(texture);
            } else {
                self.replace(
                    gpu,
                    Shown {
                        texture,
                        size,
                        planes: true,
                    },
                );
            }
            return;
        }
        if !r.to_rgba(&mut self.rgba) {
            return;
        }
        match same.filter(|s| !s.planes) {
            Some(s) => {
                gpu.write_texture(s.texture, 0, 0, size[0], size[1], &self.rgba);
                self.renderer.texture_rewritten(s.texture);
            }
            None => {
                // The picture's texels are sRGB-encoded: sampling decodes
                // them.
                let texture = gpu.create_texture(&TextureDesc {
                    width: size[0],
                    height: size[1],
                    format: TextureFormat::Rgba8UnormSrgb,
                    render_target: false,
                    label: "remote frame",
                });
                gpu.write_texture(texture, 0, 0, size[0], size[1], &self.rgba);
                self.replace(
                    gpu,
                    Shown {
                        texture,
                        size,
                        planes: false,
                    },
                );
            }
        }
    }

    fn replace<G: GpuBackend>(&mut self, gpu: &mut G, shown: Shown) {
        if let Some(old) = self.shown.replace(shown) {
            self.renderer.release_texture(gpu, old.texture);
        }
    }

    /// Lets go of the picture's texture, before the backend is closed.
    pub fn release<G: GpuBackend>(mut self, gpu: &mut G) {
        if let Some(old) = self.shown.take() {
            self.renderer.release_texture(gpu, old.texture);
        }
    }
}
