//! One frame after the other, on every system the same: what came in goes to the app, and what it shows into the
//! window.

use std::sync::Arc;

use egui::{
    FullOutput, PlatformOutput, RawInput, ScreenshotCallback, TexturesDelta, ViewportCommand,
    ViewportId,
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
            viewport_output: mut windows,
        } = output;
        self.textures.append(textures_delta);
        let shapes = self.ctx.tessellate(shapes, scale);
        let color = self.app.clear_color(&self.ctx.global_style().visuals);
        // SAFETY: the context is current, says whoever made this.
        unsafe {
            self.painter.clear(size, color);
            self.painter.paint(size, scale, &shapes, &mut self.textures);
        }
        let window = windows.remove(&ViewportId::ROOT);
        let mut commands = window.map(|window| window.commands).unwrap_or_default();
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
    /// One that nobody sees: the app thinks, and draws nothing. What came in stays for one that is seen.
    pub fn think(&mut self, input: RawInput) -> Wishes {
        let input = self.prepare(input);
        let (app, frame) = (&mut self.app, &mut self.frame);
        let mut thought = self.ctx.run_logic(&input, |ctx| app.logic(ctx, frame));
        self.kept = input;
        let commands = thought.viewport_commands.remove(&ViewportId::ROOT);
        let mut commands = commands.unwrap_or_default();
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
