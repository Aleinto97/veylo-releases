//! A real window of Windows', on the desktop this runs on: what is drawn in it is read back, and what happens to it is
//! told to the app.
#![cfg(windows)]

use std::ffi::c_void;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{
    pos2, vec2, Color32, ColorImage, Event, Key, Modifiers, PointerButton, Rect, TextureOptions,
    ViewportCommand,
};
use veylo_window::{run, App, Frame, Look};

#[link(name = "user32")]
unsafe extern "system" {
    fn PostMessageW(window: *mut c_void, what: u32, first: usize, second: isize) -> i32;
    fn GetClientRect(window: *mut c_void, rect: *mut [i32; 4]) -> i32;
    fn GetWindowRect(window: *mut c_void, rect: *mut [i32; 4]) -> i32;
    fn GetSystemMetrics(which: i32) -> i32;
    fn SetWindowPos(
        window: *mut c_void,
        after: *mut c_void,
        x: i32,
        y: i32,
        wide: i32,
        high: i32,
        how: u32,
    ) -> i32;
}

type Told = Arc<Mutex<Vec<Event>>>;
/// Red, green and blue beside each other, half of a white over them, and a picture of four points.
struct Test {
    window: usize,
    step: u32,
    since: Instant,
    told: Told,
    pictures: Arc<Mutex<Vec<Arc<ColorImage>>>>,
    points: Option<egui::TextureHandle>,
    failed: Arc<Mutex<Option<String>>>,
}
fn rect(points: [f32; 4]) -> Rect {
    Rect::from_min_size(pos2(points[0], points[1]), vec2(points[2], points[3]))
}
impl Test {
    fn window(&self) -> *mut c_void {
        std::ptr::without_provenance_mut(self.window)
    }
    fn post(&self, what: u32, first: usize, second: isize) {
        // SAFETY: a message with nothing but numbers.
        assert_ne!(
            unsafe { PostMessageW(self.window(), what, first, second) },
            0
        );
    }
    fn inside(&self) -> [i32; 2] {
        let mut rect = [0; 4];
        // SAFETY: a place for it.
        unsafe { GetClientRect(self.window(), &mut rect) };
        [rect[2], rect[3]]
    }
    fn wait_for(&mut self, is_so: bool, what: &str) {
        if is_so {
            self.step += 1;
            self.since = Instant::now();
        } else if self.since.elapsed() > Duration::from_secs(20) {
            self.failed
                .lock()
                .unwrap()
                .get_or_insert(format!("step {}: {what}", self.step));
        }
    }
}
impl App for Test {
    fn raw_input_hook(&mut self, _: &egui::Context, input: &mut egui::RawInput) {
        self.told
            .lock()
            .unwrap()
            .extend(input.events.iter().cloned());
    }
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut Frame) {
        let ctx = ui.ctx().clone();
        let painter = ctx.layer_painter(egui::LayerId::background());
        for (at, color) in [Color32::RED, Color32::GREEN, Color32::BLUE]
            .into_iter()
            .enumerate()
        {
            painter.rect_filled(rect([at as f32 * 40.0, 0.0, 40.0, 40.0]), 0.0, color);
        }
        let half = Color32::from_white_alpha(128);
        painter.rect_filled(rect([0.0, 20.0, 120.0, 20.0]), 0.0, half);
        let points = self.points.get_or_insert_with(|| {
            let four = [Color32::RED, Color32::GREEN, Color32::BLUE, Color32::WHITE];
            let image = ColorImage::new([2, 2], four.to_vec());
            ctx.load_texture("four", image, TextureOptions::NEAREST)
        });
        let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        let place = rect([0.0, 60.0, 40.0, 40.0]);
        painter.image(points.id(), place, whole, Color32::WHITE);
        // Nothing of this is seen outside of its part.
        let cut = painter.with_clip_rect(rect([100.0, 60.0, 10.0, 10.0]));
        cut.rect_filled(rect([80.0, 60.0, 100.0, 40.0]), 0.0, Color32::YELLOW);

        let told = Arc::clone(&self.told);
        let told = told.lock().unwrap();
        let has = |is: &dyn Fn(&Event) -> bool| told.iter().any(is);
        match self.step {
            0 => {
                let pictures = Arc::clone(&self.pictures);
                ctx.request_screenshot(move |image| pictures.lock().unwrap().push(image));
                self.wait_for(true, "");
            }
            1 => {
                let is_there = !self.pictures.lock().unwrap().is_empty();
                self.wait_for(is_there, "no picture of the window");
                if is_there {
                    // A key and what it writes; one that comes in two halves; the pointer, its button, the wheel.
                    self.post(0x100, 0x41, 0x001e_0001);
                    self.post(0x102, 0x61, 0x001e_0001);
                    self.post(0x101, 0x41, 0xc01e_0001_u32 as i32 as isize);
                    self.post(0x102, 0xd83d, 0);
                    self.post(0x102, 0xde00, 0);
                    self.post(0x100, 0x25, 0x014b_0001);
                    self.post(0x200, 0, 50 << 16 | 30);
                    self.post(0x201, 1, 50 << 16 | 30);
                    self.post(0x202, 0, 50 << 16 | 30);
                    self.post(0x20a, 240 << 16, 0);
                }
            }
            2 => {
                let is_told = has(&|event| matches!(event, Event::Text(text) if text == "a"))
                    && has(&|event| matches!(event, Event::Text(text) if text == "😀"))
                    && has(&|event| {
                        matches!(
                            event,
                            Event::Key {
                                key: Key::A,
                                physical_key: Some(Key::A),
                                pressed: true,
                                ..
                            }
                        )
                    })
                    && has(&|event| {
                        matches!(
                            event,
                            Event::Key {
                                key: Key::A,
                                pressed: false,
                                ..
                            }
                        )
                    })
                    && has(&|event| {
                        matches!(
                            event,
                            Event::Key {
                                key: Key::ArrowLeft,
                                ..
                            }
                        )
                    })
                    && has(&|event| {
                        matches!(
                            event,
                            Event::PointerButton {
                                button: PointerButton::Primary,
                                pressed: false,
                                ..
                            }
                        )
                    })
                    && has(
                        &|event| matches!(event, Event::MouseWheel { delta, .. } if delta.y == 2.0),
                    );
                self.wait_for(is_told, "not all was told");
                if is_told {
                    ctx.copy_text("città 😀\nzwei".into());
                }
            }
            3 => {
                // (Shift and Insert, whatever is held: here nothing is, so it is one of the keys that only paste.)
                self.wait_for(true, "");
                ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true));
            }
            4 => {
                // SAFETY: a plain call.
                let screen = [0, 1].map(|which| unsafe { GetSystemMetrics(which) });
                let is_full = self.inside() == screen;
                let is_known = ctx.input(|i| i.viewport().fullscreen) == Some(true);
                self.wait_for(is_full && is_known, "it does not fill the screen");
                if is_full && is_known {
                    ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
                }
            }
            5 => {
                // SAFETY: a plain call.
                let screen = [0, 1].map(|which| unsafe { GetSystemMetrics(which) });
                let is_back = self.inside() != screen
                    && ctx.input(|i| i.viewport().fullscreen) == Some(false);
                self.wait_for(is_back, "it is not as it was");
                if is_back {
                    // SAFETY: a window of this process.
                    unsafe {
                        SetWindowPos(self.window(), std::ptr::null_mut(), 0, 0, 500, 450, 2 | 4)
                    };
                }
            }
            6 => {
                let mut outer = [0; 4];
                // SAFETY: a place for it.
                unsafe { GetWindowRect(self.window(), &mut outer) };
                let [wide, high] = self.inside();
                let size = ctx.content_rect().size() * ctx.pixels_per_point();
                let is_so = outer[2] - outer[0] == 500 && size == vec2(wide as f32, high as f32);
                self.wait_for(is_so, "it has another size than it was given");
                if is_so {
                    // No smaller than it may be, whatever somebody asks for.
                    // SAFETY: a window of this process.
                    unsafe {
                        SetWindowPos(self.window(), std::ptr::null_mut(), 0, 0, 50, 50, 2 | 4)
                    };
                }
            }
            7 => {
                let scale = ctx.pixels_per_point();
                let [wide, high] = self.inside().map(|side| side as f32 / scale);
                let is_so = (wide - 200.0).abs() < 2.0 && (high - 150.0).abs() < 2.0;
                self.wait_for(is_so, "it is smaller than it may be");
                if is_so {
                    let pictures = Arc::clone(&self.pictures);
                    ctx.request_screenshot(move |image| pictures.lock().unwrap().push(image));
                }
            }
            8 => {
                let is_there = self.pictures.lock().unwrap().len() == 2;
                self.wait_for(is_there, "no picture after it was resized");
                if is_there {
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                }
            }
            _ => {}
        }
        if self.failed.lock().unwrap().is_some() {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        ctx.request_repaint_after(Duration::from_millis(10));
    }
    fn logic(&mut self, ctx: &egui::Context, _: &mut Frame) {
        // (Nobody sees it any more, and it still thinks.)
        if self.step == 9 && ctx.input(|i| i.viewport().minimized) == Some(true) {
            self.step = 10;
            // As somebody who presses the cross.
            self.post(0x10, 0, 0);
        }
        ctx.request_repaint_after(Duration::from_millis(10));
    }
}

#[test]
fn a_window_is_drawn_in_and_tells_what_happens_to_it() {
    let (told, pictures, failed) = (Told::default(), Arc::default(), Arc::default());
    let look = Look {
        title: "Veylo's test".into(),
        id: "veylo-test".into(),
        size: [400.0, 300.0],
        least: [200.0, 150.0],
        icon: None,
    };
    let of_app = (
        Arc::clone(&told),
        Arc::clone(&pictures),
        Arc::clone(&failed),
    );
    let ended = run(
        &look,
        Box::new(move |cc| {
            let graphics = cc.graphics.ok_or("no graphics")?;
            println!("{graphics:?}");
            assert!(graphics.is_clear, "nothing can lie under it");
            let (told, pictures, failed) = of_app;
            Ok(Box::new(Test {
                window: graphics.window as usize,
                step: 0,
                since: Instant::now(),
                told,
                pictures,
                points: None,
                failed,
            }))
        }),
    );
    ended.unwrap();
    assert_eq!(*failed.lock().unwrap(), None);
    let pictures = pictures.lock().unwrap();
    assert_eq!(pictures.len(), 2);
    for picture in pictures.iter() {
        let picture: &Arc<ColorImage> = picture;
        let scale = picture.width() as f32
            / if picture.width() > picture.height() * 5 / 4 && picture.width() >= 400 {
                400.0
            } else {
                200.0
            };
        let at = |x: f32, y: f32| {
            let place = [(x * scale) as usize, (y * scale) as usize];
            picture[(place[0], place[1])].to_array()
        };
        let is_like = |seen: [u8; 4], wanted: [u8; 4]| {
            let is = (0..4).all(|c| seen[c].abs_diff(wanted[c]) <= 1);
            assert!(is, "{seen:?}, not {wanted:?} ({scale})");
        };
        is_like(at(20.0, 10.0), [255, 0, 0, 255]);
        is_like(at(60.0, 10.0), [0, 255, 0, 255]);
        is_like(at(100.0, 10.0), [0, 0, 255, 255]);
        is_like(at(20.0, 30.0), [255, 128, 128, 255]);
        is_like(at(100.0, 30.0), [128, 128, 255, 255]);
        for (x, y, wanted) in [
            (10.0, 70.0, [255, 0, 0, 255]),
            (30.0, 70.0, [0, 255, 0, 255]),
            (10.0, 90.0, [0, 0, 255, 255]),
            (30.0, 90.0, [255, 255, 255, 255]),
            (105.0, 65.0, [255, 255, 0, 255]),
            // Beside what is cut out, and where nothing is.
            (95.0, 65.0, [0, 0, 0, 255]),
            (115.0, 65.0, [0, 0, 0, 255]),
            (105.0, 75.0, [0, 0, 0, 255]),
            (150.0, 120.0, [0, 0, 0, 255]),
        ] {
            is_like(at(x, y), wanted);
        }
    }
    let told = told.lock().unwrap();
    let first = told.iter().find_map(|event| match event {
        Event::PointerMoved(at) => Some(*at),
        _ => None,
    });
    assert!(first.is_some());
    // What was held by nobody was not told as held.
    assert!(!told.iter().any(
        |event| matches!(event, Event::Key { modifiers, .. } if *modifiers != Modifiers::NONE)
    ));
}
