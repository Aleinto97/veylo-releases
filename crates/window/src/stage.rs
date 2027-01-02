//! One frame after the other, on every system the same: what came in goes to the app, and what it shows into the
//! window.

use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::epaint::Drawing;
use egui::{
    FullOutput, PlatformOutput, RawInput, ScreenshotCallback, TexturesDelta, ViewportCommand,
};

use crate::due::Due;
use crate::gl::Gl;
use crate::paint::Paint;
use crate::{App, Create, CreationContext, Frame};

/// The app, and all it needs to be seen.
pub struct Stage {
    ctx: egui::Context,
    app: Box<dyn App>,
    frame: Frame,
    painter: Box<dyn Paint>,
    gl: Option<Arc<Gl>>,
    /// What came in while nobody saw the window, for the first frame that is seen again.
    kept: RawInput,
    /// Changes of the pictures that were not painted yet.
    textures: TexturesDelta,
    /// The frame as it was drawn last: its room is used again.
    drawing: Drawing,
    /// Who wants the next frame as a picture.
    wanted: Vec<ScreenshotCallback>,
}
/// What the app asks of its window after a frame.
#[derive(Default)]
pub struct Wishes {
    pub output: PlatformOutput,
    pub commands: Vec<ViewportCommand>,
}
impl Wishes {
    pub fn closes(&self) -> bool {
        self.commands.contains(&ViewportCommand::Close)
    }
}

impl Stage {
    /// `gl`: what the painter draws with, if that is OpenGL.
    ///
    /// # Safety
    /// What the painter draws with is there (OpenGL: its context is current), here and whenever something is asked of
    /// this.
    pub unsafe fn new(
        painter: Box<dyn Paint>,
        gl: Option<Arc<Gl>>,
        due: Arc<Due>,
        create: Create<'_>,
    ) -> Result<Self, String> {
        let ctx = egui::Context::default();
        due.now();
        ctx.set_request_repaint_callback(move |asked| due.after(asked.delay));
        let app = create(&CreationContext {
            egui_ctx: ctx.clone(),
            gl: gl.as_ref(),
            #[cfg(any(windows, target_os = "macos"))]
            graphics: None,
        })?;
        Ok(Self {
            ctx,
            app,
            frame: Frame::default(),
            painter,
            gl,
            kept: RawInput::default(),
            textures: TexturesDelta::default(),
            drawing: Drawing::default(),
            wanted: Vec::new(),
        })
    }
    pub fn ctx(&self) -> &egui::Context {
        &self.ctx
    }
    pub fn painter(&self) -> &dyn Paint {
        &*self.painter
    }
    fn prepare(&mut self, input: RawInput) -> RawInput {
        let mut all = std::mem::take(&mut self.kept);
        all.append(input);
        all.max_texture_side = Some(self.painter.max_texture_side());
        self.app.raw_input_hook(&self.ctx, &mut all);
        all
    }

    /// A frame that is seen, `size` pixels large. It is painted into the framebuffer that is bound.
    pub fn show(&mut self, input: RawInput, size: [u32; 2]) -> Wishes {
        let input = self.prepare(input);
        let (app, frame) = (&mut self.app, &mut self.frame);
        let output = self.ctx.run_ui(input, |ui| {
            app.logic(ui.ctx(), frame);
            app.ui(ui, frame);
        });
        let FullOutput {
            platform_output: output,
            textures_delta,
            shapes,
            pixels_per_point: scale,
            mut commands,
            ..
        } = output;
        self.textures.append(textures_delta);
        self.ctx.draw(shapes, &mut self.drawing);
        // (What covers everything in one colour is the ground of it all, and is painted only once.)
        let color = self.drawing.ground.map_or_else(
            || self.app.clear_color(&self.ctx.global_style().visuals),
            |ground| ground.to_array().map(|part| f32::from(part) / 255.),
        );
        // SAFETY: the context is current, says whoever made this.
        unsafe {
            self.painter.clear(size, color);
            let (since, bytes) = (Instant::now(), self.textures.bytes());
            self.painter
                .paint(size, scale, &self.drawing, &mut self.textures);
            self.learn(bytes, since.elapsed());
        }
        self.keep_wanted(&mut commands);
        if !self.wanted.is_empty() {
            // SAFETY: as above.
            let picture = Arc::new(unsafe { self.painter.read(size) });
            for wanted in self.wanted.drain(..) {
                wanted.complete(Arc::clone(&picture));
            }
        }
        Wishes { output, commands }
    }
    /// How much of the pictures that come gently goes to the graphics with the next frame: what this machine does in
    /// a few milliseconds, by what it did just now.
    fn learn(&self, bytes: usize, took: Duration) {
        const FOR: f64 = 0.004;
        const SOME: usize = 1 << 18;
        const RANGE: [usize; 2] = [1 << 19, 1 << 24];
        if bytes < SOME {
            return;
        }
        let could = bytes as f64 * FOR / took.as_secs_f64().max(1e-6);
        self.ctx.options_mut(|options| {
            let now = options.picture_bytes_a_frame;
            // (One that was held up by something else counts for half.)
            let next = (now as f64 + could.min(RANGE[1] as f64)) / 2.;
            options.picture_bytes_a_frame = (next as usize).clamp(RANGE[0], RANGE[1]);
        });
    }
    /// One that nobody sees: the app thinks, and draws nothing. What came in stays for one that is seen.
    pub fn think(&mut self, input: RawInput) -> Wishes {
        let input = self.prepare(input);
        let (app, frame) = (&mut self.app, &mut self.frame);
        let mut thought = self.ctx.run_logic(&input, |ctx| app.logic(ctx, frame));
        self.kept = input;
        let mut commands = std::mem::take(&mut thought.commands);
        self.keep_wanted(&mut commands);
        Wishes {
            output: thought.platform_output,
            commands,
        }
    }
    fn keep_wanted(&mut self, commands: &mut Vec<ViewportCommand>) {
        commands.retain(|command| match command {
            ViewportCommand::Screenshot(wanted) => {
                self.wanted.push(wanted.clone());
                false
            }
            _ => true,
        });
    }
    /// The context is gone.
    pub fn lost(&mut self) {
        self.app.lost();
    }
    /// The window goes.
    pub fn close(mut self) {
        self.app.on_exit(self.gl.as_deref());
        // (What the app holds of the context goes while that is there.)
        drop(self.app);
        // SAFETY: as above.
        unsafe { self.painter.destroy() };
    }
}
