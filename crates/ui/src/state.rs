//! What is made of the input: where the pointer is and what it does, which keys are held, how far the wheel goes.

use std::collections::{HashSet, VecDeque};
use std::time::Duration;

use crate::input::{
    Event, Key, Modifiers, MouseWheelSource, MouseWheelUnit, PointerButton, RawInput,
    SafeAreaInsets, TouchDeviceId, TouchId, TouchPhase, ViewportInfo,
};
use crate::math::{exponential_smooth_factor, vec2, Pos2, Rect, Vec2};

/// What is a click, and how far a wheel goes.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct InputOptions {
    /// Points to a notch of the wheel.
    pub line_scroll_speed: f32,
    /// Whoever moves further than this holds something and does not click.
    pub max_click_dist: f32,
    /// So does whoever holds it longer than this, in seconds.
    pub max_click_duration: f64,
    pub max_double_click_delay: f64,
}
impl Default for InputOptions {
    fn default() -> Self {
        Self {
            line_scroll_speed: 40.,
            max_click_dist: 6.,
            max_click_duration: 0.8,
            max_double_click_delay: 0.3,
        }
    }
}

#[derive(Clone, Debug)]
pub struct InputState {
    /// As it came.
    pub raw: RawInput,
    pub pointer: PointerState,
    /// Fingers that are on the screen.
    touches: HashSet<(TouchDeviceId, TouchId)>,
    /// There were some before.
    pub(crate) has_fingers: bool,
    wheel: Wheel,
    /// How far what is under the pointer is to go now.
    pub smooth_scroll_delta: Vec2,
    screen: Rect,
    covered: SafeAreaInsets,
    pub pixels_per_point: f32,
    pub max_texture_side: usize,
    pub time: f64,
    /// Since the last frame.
    pub unstable_dt: f32,
    pub predicted_dt: f32,
    /// How long a frame lasts for whatever moves: as long as the last one if frames follow each other, else as long
    /// as one should.
    pub stable_dt: f32,
    pub focused: bool,
    pub modifiers: Modifiers,
    pub keys_down: HashSet<Key>,
    /// What nobody has taken yet.
    pub events: Vec<Event>,
    options: InputOptions,
}
impl Default for InputState {
    fn default() -> Self {
        Self {
            raw: RawInput::default(),
            pointer: PointerState::default(),
            touches: HashSet::new(),
            has_fingers: false,
            wheel: Wheel::default(),
            smooth_scroll_delta: Vec2::ZERO,
            screen: Rect::from_min_size(Pos2::ZERO, vec2(10_000., 10_000.)),
            covered: SafeAreaInsets::default(),
            pixels_per_point: 1.,
            max_texture_side: 2048,
            time: 0.,
            unstable_dt: 1. / 60.,
            predicted_dt: 1. / 60.,
            stable_dt: 1. / 60.,
            focused: false,
            modifiers: Modifiers::NONE,
            keys_down: HashSet::new(),
            events: Vec::new(),
            options: InputOptions::default(),
        }
    }
}
impl InputState {
    /// `follows`: the last frame asked for this one.
    pub(crate) fn begin(
        &mut self,
        mut new: RawInput,
        follows: bool,
        pixels_per_point: f32,
        options: InputOptions,
    ) {
        let time = new.time.unwrap_or(self.time + f64::from(new.predicted_dt));
        self.unstable_dt = (time - self.time) as f32;
        self.stable_dt = if follows {
            self.unstable_dt
        } else {
            new.predicted_dt
        };
        self.predicted_dt = new.predicted_dt;
        self.time = time;
        self.pixels_per_point = pixels_per_point;
        self.options = options;
        self.screen = new.screen_rect.unwrap_or(self.screen);
        self.covered = new.safe_area_insets.unwrap_or(self.covered);
        self.max_texture_side = new.max_texture_side.unwrap_or(self.max_texture_side);
        self.focused = new.focused;
        self.pointer.begin(time, &new.events, options);
        self.wheel.now = Vec2::ZERO;
        for event in &mut new.events {
            match event {
                Event::Key {
                    key,
                    pressed,
                    repeat,
                    ..
                } => {
                    if *pressed {
                        *repeat = !self.keys_down.insert(*key);
                    } else {
                        self.keys_down.remove(key);
                    }
                }
                Event::MouseWheel {
                    unit,
                    delta,
                    phase,
                    source,
                    modifiers,
                } => {
                    let points = match unit {
                        MouseWheelUnit::Point => *delta,
                        MouseWheelUnit::Line => *delta * options.line_scroll_speed,
                        MouseWheelUnit::Page => *delta * self.screen.height(),
                    };
                    let is_small = *unit == MouseWheelUnit::Point && points.length() < 8.;
                    self.wheel
                        .turn(time, points, is_small, *phase, *source, *modifiers);
                }
                Event::ModifiersChanged(modifiers) => self.modifiers = *modifiers,
                Event::WindowFocused(false) => {
                    self.keys_down.clear();
                    self.modifiers = Modifiers::NONE;
                }
                Event::Touch {
                    device_id,
                    id,
                    phase,
                    ..
                } => match phase {
                    TouchPhase::Start => {
                        self.has_fingers = true;
                        self.touches.insert((*device_id, *id));
                    }
                    TouchPhase::Move => {}
                    TouchPhase::End | TouchPhase::Cancel => {
                        self.touches.remove(&(*device_id, *id));
                    }
                },
                _ => {}
            }
        }
        self.smooth_scroll_delta = self.wheel.go(time, self.stable_dt.min(0.1));
        self.events.clone_from(&new.events);
        self.raw = new;
    }
    pub fn viewport(&self) -> &ViewportInfo {
        &self.raw.viewport
    }
    /// The whole window.
    pub fn viewport_rect(&self) -> Rect {
        self.screen
    }
    /// What the system does not cover of it.
    pub fn content_rect(&self) -> Rect {
        let SafeAreaInsets {
            left,
            right,
            top,
            bottom,
        } = self.covered;
        Rect::from_min_max(
            self.screen.min + vec2(left, top),
            self.screen.max - vec2(right, bottom),
        )
    }
    /// The wheel is being turned, or was a moment ago.
    pub(crate) fn is_scrolling(&self) -> bool {
        self.wheel.state != Turning::Not
    }
    pub(crate) fn since_wheel(&self) -> f32 {
        (self.time - self.wheel.last) as f32
    }
    pub(crate) fn wheel_source(&self) -> MouseWheelSource {
        self.wheel.source
    }
    /// When there is something to be shown again, only because of this.
    pub(crate) fn wants_frame_after(&self) -> Option<Duration> {
        let is_moving = self.pointer.is_new() || self.wheel.left.abs().max_elem() > 0.2;
        if is_moving
            || !self.events.is_empty()
            || !self.raw.hovered_files.is_empty()
            || !self.raw.dropped_files.is_empty()
        {
            return Some(Duration::ZERO);
        }
        // A finger that stays becomes a long press without any event.
        let pressed = self.pointer.press_start_time?;
        let held = self.time - pressed;
        let is_waiting = self.any_touches() && !self.pointer.is_decidedly_dragging();
        (is_waiting && held < self.options.max_click_duration)
            .then(|| Duration::from_secs_f64(self.options.max_click_duration - held))
    }
    /// Takes every press of a key out, and says how many there were.
    pub fn count_and_consume_key(&mut self, modifiers: Modifiers, asked: Key) -> usize {
        let before = self.events.len();
        self.events.retain(|event| {
            !matches!(event, Event::Key { key, modifiers: held, pressed: true, .. }
                if *key == asked && held.matches_logically(modifiers))
        });
        before - self.events.len()
    }
    pub fn consume_key(&mut self, modifiers: Modifiers, key: Key) -> bool {
        self.count_and_consume_key(modifiers, key) > 0
    }
    pub fn num_presses(&self, asked: Key) -> usize {
        let is_it = |event: &&Event| matches!(event, Event::Key { key, pressed: true, .. } if *key == asked);
        self.events.iter().filter(is_it).count()
    }
    pub fn key_pressed(&self, key: Key) -> bool {
        self.num_presses(key) > 0
    }
    pub fn key_down(&self, key: Key) -> bool {
        self.keys_down.contains(&key)
    }
    pub fn any_touches(&self) -> bool {
        !self.touches.is_empty()
    }
    /// A finger has just been held long enough without moving.
    pub(crate) fn is_long_touch(&self) -> bool {
        self.any_touches() && self.pointer.is_long_press()
    }
}

/// What the wheel is doing.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
enum Turning {
    #[default]
    Not,
    /// By notches: what they say is spread over a few frames.
    ByNotches,
    /// By fingers, which are as smooth as they are.
    ByFingers,
}
#[derive(Clone, Debug)]
struct Wheel {
    state: Turning,
    source: MouseWheelSource,
    modifiers: Modifiers,
    last: f64,
    /// What is still to come, and what comes now.
    left: Vec2,
    now: Vec2,
}
impl Default for Wheel {
    fn default() -> Self {
        Self {
            state: Turning::Not,
            source: MouseWheelSource::Unknown,
            modifiers: Modifiers::NONE,
            last: f64::NEG_INFINITY,
            left: Vec2::ZERO,
            now: Vec2::ZERO,
        }
    }
}
impl Wheel {
    fn turn(
        &mut self,
        time: f64,
        mut by: Vec2,
        is_small: bool,
        phase: TouchPhase,
        source: MouseWheelSource,
        held: Modifiers,
    ) {
        self.rest(time);
        self.last = time;
        self.source = source;
        match phase {
            TouchPhase::Start => {
                self.state = Turning::ByFingers;
                self.modifiers = held;
            }
            TouchPhase::Move => {
                if self.state == Turning::ByFingers {
                    self.modifiers |= held;
                } else {
                    self.state = Turning::ByNotches;
                    self.modifiers = held;
                }
                // With Shift it goes to the side.
                match (self.modifiers.shift, self.modifiers.alt) {
                    (true, false) => by = vec2(by.x + by.y, 0.),
                    (false, true) => by = vec2(0., by.x + by.y),
                    _ => {}
                }
                if is_small || self.state == Turning::ByFingers {
                    self.now += by;
                } else {
                    self.left += by;
                }
            }
            TouchPhase::End | TouchPhase::Cancel => {
                self.state = Turning::Not;
                self.modifiers = Modifiers::NONE;
                (self.left, self.now) = (Vec2::ZERO, Vec2::ZERO);
            }
        }
    }
    /// How far it goes in this frame. (With Ctrl it makes larger or smaller, which nothing here does.)
    fn go(&mut self, time: f64, frame: f32) -> Vec2 {
        let part = exponential_smooth_factor(0.9, 0.1, frame);
        for side in 0..2 {
            let its = match self.left[side] {
                left if left.abs() < 1. => left,
                left => left * part,
            };
            self.now[side] += its;
            self.left[side] -= its;
        }
        if self.now == Vec2::ZERO {
            self.rest(time);
        }
        let Modifiers {
            ctrl,
            mac_cmd,
            command,
            ..
        } = self.modifiers;
        if ctrl || mac_cmd || command {
            Vec2::ZERO
        } else {
            self.now
        }
    }
    /// It ends when nothing has come for a while. (Fingers can lie still on a trackpad.)
    fn rest(&mut self, time: f64) {
        let is_held = self.state == Turning::ByFingers && self.source == MouseWheelSource::Trackpad;
        if time - self.last > if is_held { 1. } else { 0.15 } {
            self.state = Turning::Not;
            self.modifiers = Modifiers::NONE;
        }
    }
}

/// How often it was clicked in a row at one place.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Click {
    pub pos: Pos2,
    pub count: u32,
    pub modifiers: Modifiers,
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum PointerEvent {
    Moved,
    Pressed(PointerButton),
    Released(PointerButton, Option<Click>),
}
#[derive(Clone, Debug)]
pub struct PointerState {
    time: f64,
    latest_pos: Option<Pos2>,
    interact_pos: Option<Pos2>,
    delta: Vec2,
    velocity: Vec2,
    /// Where it was in the last tenth of a second.
    trail: VecDeque<(f64, Pos2)>,
    down: [bool; 5],
    press_origin: Option<Pos2>,
    press_start_time: Option<f64>,
    has_moved: bool,
    began_dragging: bool,
    /// How many clicks in a row the last press was.
    pub(crate) presses: u32,
    last_click: Option<Pos2>,
    /// The last one, and the one before.
    clicked: [f64; 2],
    last_move_time: f64,
    pub(crate) events: Vec<PointerEvent>,
    options: InputOptions,
}
impl Default for PointerState {
    fn default() -> Self {
        Self {
            time: f64::NEG_INFINITY,
            latest_pos: None,
            interact_pos: None,
            delta: Vec2::ZERO,
            velocity: Vec2::ZERO,
            trail: VecDeque::new(),
            down: [false; 5],
            press_origin: None,
            press_start_time: None,
            has_moved: false,
            began_dragging: false,
            presses: 0,
            last_click: None,
            clicked: [f64::NEG_INFINITY; 2],
            last_move_time: f64::NEG_INFINITY,
            events: Vec::new(),
            options: InputOptions::default(),
        }
    }
}
impl PointerState {
    fn begin(&mut self, time: f64, events: &[Event], options: InputOptions) {
        let was_dragging = self.is_decidedly_dragging();
        self.time = time;
        self.options = options;
        self.events.clear();
        let before = self.latest_pos;
        self.interact_pos = before;
        let mut is_gone = false;
        for event in events {
            match event {
                Event::PointerMoved(pos) => {
                    self.is_at(*pos);
                    let is_far = |from: Pos2| from.distance(*pos) > options.max_click_dist;
                    self.has_moved |= self.press_origin.is_some_and(is_far);
                    self.last_move_time = time;
                    self.events.push(PointerEvent::Moved);
                }
                Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers,
                } => {
                    self.is_at(*pos);
                    let count = self.clicks(time, *pos);
                    if *pressed {
                        // (Where it was before says nothing about how fast it is from here on.)
                        self.trail.clear();
                        self.press_origin = Some(*pos);
                        self.press_start_time = Some(time);
                        self.has_moved = false;
                        self.presses = count;
                        self.events.push(PointerEvent::Pressed(*button));
                    } else {
                        let click = self.could_be_click().then_some(Click {
                            pos: *pos,
                            count,
                            modifiers: *modifiers,
                        });
                        if click.is_some() {
                            self.clicked = [time, self.clicked[0]];
                            self.last_click = Some(*pos);
                        }
                        self.events.push(PointerEvent::Released(*button, click));
                        self.press_origin = None;
                        self.press_start_time = None;
                    }
                    self.down[*button as usize] = *pressed;
                }
                Event::PointerGone => {
                    self.latest_pos = None;
                    is_gone = true;
                }
                _ => {}
            }
        }
        self.delta = match (before, self.latest_pos) {
            (Some(from), Some(to)) => to - from,
            _ => Vec2::ZERO,
        };
        if let Some(pos) = self.latest_pos {
            self.trail.push_back((time, pos));
        }
        while self.trail.len() > 2 && self.trail.front().is_some_and(|(at, _)| *at < time - 0.1) {
            self.trail.pop_front();
        }
        self.velocity = match (self.trail.front(), self.trail.back()) {
            (Some((from, a)), Some((to, b))) if self.trail.len() > 2 && to - from > 0.01 => {
                (*b - *a) / (to - from) as f32
            }
            _ => Vec2::ZERO,
        };
        if self.velocity != Vec2::ZERO {
            self.last_move_time = time;
        }
        if is_gone {
            self.trail.clear();
        }
        self.began_dragging = self.is_decidedly_dragging() && !was_dragging;
    }
    fn is_at(&mut self, pos: Pos2) {
        self.latest_pos = Some(pos);
        self.interact_pos = Some(pos);
    }
    fn is_new(&self) -> bool {
        !self.events.is_empty() || self.delta != Vec2::ZERO
    }
    /// How many clicks in a row one here and now would be.
    fn clicks(&self, time: f64, pos: Pos2) -> u32 {
        let near = self
            .last_click
            .is_none_or(|last| last.distance(pos) < self.options.max_click_dist);
        let is_soon = |a: f64, b: f64| a - b < self.options.max_double_click_delay;
        let [last, before] = self.clicked;
        match (near && is_soon(time, last), is_soon(last, before)) {
            (false, _) => 1,
            (true, false) => 2,
            (true, true) => 3,
        }
    }
    pub fn delta(&self) -> Vec2 {
        self.delta
    }
    /// In points a second.
    pub fn velocity(&self) -> Vec2 {
        self.velocity
    }
    pub(crate) fn is_still(&self) -> bool {
        self.velocity == Vec2::ZERO
    }
    /// Where it was pressed, while it is held.
    pub fn press_origin(&self) -> Option<Pos2> {
        self.press_origin
    }
    pub fn latest_pos(&self) -> Option<Pos2> {
        self.latest_pos
    }
    pub fn hover_pos(&self) -> Option<Pos2> {
        self.latest_pos
    }
    /// Where it is, or was when it went in this frame. (A finger is gone the moment it is lifted.)
    pub fn interact_pos(&self) -> Option<Pos2> {
        self.interact_pos
    }
    pub fn time_since_last_movement(&self) -> f32 {
        (self.time - self.last_move_time) as f32
    }
    pub(crate) fn time_since_last_click(&self) -> f32 {
        (self.time - self.clicked[0]) as f32
    }
    pub fn any_pressed(&self) -> bool {
        self.events
            .iter()
            .any(|event| matches!(event, PointerEvent::Pressed(_)))
    }
    pub fn any_released(&self) -> bool {
        self.events
            .iter()
            .any(|event| matches!(event, PointerEvent::Released(..)))
    }
    pub fn any_click(&self) -> bool {
        self.events
            .iter()
            .any(|event| matches!(event, PointerEvent::Released(_, Some(_))))
    }
    pub fn any_down(&self) -> bool {
        self.down.contains(&true)
    }
    pub fn primary_pressed(&self) -> bool {
        self.events
            .contains(&PointerEvent::Pressed(PointerButton::Primary))
    }
    pub fn primary_released(&self) -> bool {
        let is_it = |event: &PointerEvent| {
            matches!(event, PointerEvent::Released(PointerButton::Primary, _))
        };
        self.events.iter().any(is_it)
    }
    pub fn primary_clicked(&self) -> bool {
        self.click(PointerButton::Primary).is_some()
    }
    pub(crate) fn click(&self, asked: PointerButton) -> Option<Click> {
        self.events.iter().find_map(|event| match event {
            PointerEvent::Released(button, click) if *button == asked => *click,
            _ => None,
        })
    }
    pub fn button_down(&self, button: PointerButton) -> bool {
        self.down[button as usize]
    }
    pub fn primary_down(&self) -> bool {
        self.button_down(PointerButton::Primary)
    }
    /// What is held now, or was let go in this frame, may have been no more than a click.
    pub(crate) fn could_be_click(&self) -> bool {
        let is_short = |since: f64| self.time - since <= self.options.max_click_duration;
        (self.any_down() || self.any_released())
            && !self.has_moved
            && self.press_start_time.is_none_or(is_short)
    }
    /// It is held, and for more than a click.
    pub fn is_decidedly_dragging(&self) -> bool {
        (self.any_down() || self.any_released())
            && !self.any_pressed()
            && !self.could_be_click()
            && !self.any_click()
    }
    fn is_long_press(&self) -> bool {
        let is_long = |since: f64| self.time - since > self.options.max_click_duration;
        self.began_dragging
            && !self.has_moved
            && self.primary_down()
            && self.press_start_time.is_some_and(is_long)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::pos2;

    fn at(input: &mut InputState, time: f64, events: Vec<Event>) {
        let raw = RawInput {
            time: Some(time),
            events,
            ..RawInput::default()
        };
        input.begin(raw, true, 1., InputOptions::default());
    }
    fn button(pressed: bool) -> Event {
        Event::PointerButton {
            pos: pos2(5., 5.),
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    #[test]
    fn clicks_in_a_row_are_counted() {
        let mut input = InputState::default();
        let mut clicks = Vec::new();
        for (i, time) in [1., 1.2, 1.4, 5.].into_iter().enumerate() {
            at(&mut input, time, vec![button(true)]);
            assert!(
                input.pointer.primary_down() && !input.pointer.any_click(),
                "{i}"
            );
            at(&mut input, time + 0.05, vec![button(false)]);
            clicks.push(input.pointer.click(PointerButton::Primary).unwrap().count);
        }
        assert_eq!(clicks, [1, 2, 3, 1]);
    }
    #[test]
    fn whoever_moves_or_waits_does_not_click() {
        let mut input = InputState::default();
        at(&mut input, 1., vec![button(true)]);
        at(&mut input, 1.1, vec![Event::PointerMoved(pos2(20., 5.))]);
        assert!(input.pointer.is_decidedly_dragging() && !input.is_long_touch());
        at(&mut input, 1.2, vec![button(false)]);
        assert!(input.pointer.any_released() && !input.pointer.any_click());

        let finger = |phase| Event::Touch {
            device_id: TouchDeviceId(0),
            id: TouchId(1),
            phase,
            pos: pos2(5., 5.),
            force: None,
        };
        at(
            &mut input,
            2.,
            vec![finger(TouchPhase::Start), button(true)],
        );
        at(&mut input, 2.1, Vec::new());
        assert!(input
            .wants_frame_after()
            .is_some_and(|after| (after.as_secs_f64() - 0.7).abs() < 1e-3));
        at(&mut input, 2.9, Vec::new());
        assert!(input.is_long_touch());
        at(&mut input, 3., Vec::new());
        assert!(!input.is_long_touch(), "once");
        at(
            &mut input,
            3.1,
            vec![finger(TouchPhase::End), button(false), Event::PointerGone],
        );
        assert!(!input.any_touches() && input.pointer.hover_pos().is_none());
        assert!(!input.pointer.any_click() && input.pointer.interact_pos().is_some());
    }
    #[test]
    fn a_notch_of_the_wheel_is_spread_and_goes_as_far() {
        let mut input = InputState::default();
        let turn = Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: vec2(0., -1.),
            phase: TouchPhase::Move,
            source: MouseWheelSource::Wheel,
            modifiers: Modifiers::SHIFT,
        };
        at(&mut input, 1., Vec::new());
        at(&mut input, 1.016, vec![turn]);
        let mut all = input.smooth_scroll_delta;
        assert!(all.x < -5. && all.x > -30. && all.y == 0., "{all:?}");
        for i in 2..60 {
            at(&mut input, 1. + 0.016 * f64::from(i), Vec::new());
            all += input.smooth_scroll_delta;
        }
        assert!((all.x + 40.).abs() < 0.01, "{all:?}");
        assert!(!input.is_scrolling());
    }
    #[test]
    fn a_held_key_repeats_and_is_taken_once() {
        let mut input = InputState::default();
        let key = |pressed| Event::Key {
            key: Key::A,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        at(&mut input, 1., vec![key(true)]);
        assert!(matches!(input.events[0], Event::Key { repeat: false, .. }));
        at(&mut input, 1.1, vec![key(true), key(true)]);
        assert!(
            matches!(input.events[0], Event::Key { repeat: true, .. }) && input.key_down(Key::A)
        );
        assert_eq!(input.count_and_consume_key(Modifiers::NONE, Key::A), 2);
        assert!(!input.key_pressed(Key::A));
        at(&mut input, 1.2, vec![Event::WindowFocused(false)]);
        assert!(!input.key_down(Key::A));
    }
}
