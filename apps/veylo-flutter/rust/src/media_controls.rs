use std::{sync::OnceLock, thread, time::Duration};

use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};

type Request = (Value, oneshot::Sender<Value>);

pub async fn request(args: Value) -> Value {
    // Keep the Windows controls in one WinRT apartment and run the Linux MPRIS
    // service on the same thread as its callbacks.
    static WORKER: OnceLock<Option<mpsc::UnboundedSender<Request>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (sender, mut receiver) = mpsc::unbounded_channel::<Request>();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?;
        thread::Builder::new()
            .name("veylo-media".into())
            .spawn(move || {
                let Some(mut media) = DesktopMedia::new() else {
                    return;
                };
                tokio::task::LocalSet::new().block_on(&runtime, async move {
                    while let Some((args, reply)) = receiver.recv().await {
                        let _ = reply.send(media.handle(&args).await);
                    }
                });
            })
            .ok()?;
        Some(sender)
    });

    let (reply, result) = oneshot::channel();
    if worker
        .as_ref()
        .is_some_and(|worker| worker.send((args, reply)).is_ok())
    {
        return result.await.unwrap_or_else(|_| json!({}));
    }
    json!({})
}

struct Session {
    token: u64,
    title: String,
    subtitle: String,
    has_next: bool,
    has_prev: bool,
    duration: Duration,
    position: Duration,
    playing: bool,
    speed: f64,
    #[cfg(target_os = "linux")]
    updated: std::time::Instant,
}

enum Command {
    Button(&'static str),
    Position(Duration),
    #[cfg(target_os = "linux")]
    Offset(mpris_server::Time),
}

impl Command {
    fn encode(self, session: &Session) -> Option<String> {
        let position = match self {
            Self::Button("next") if !session.has_next => return None,
            Self::Button("prev") if !session.has_prev => return None,
            Self::Button(button) => return Some(button.to_owned()),
            Self::Position(position) => position,
            #[cfg(target_os = "linux")]
            Self::Offset(offset) => {
                let current =
                    linux::time(session.position).saturating_add(linux::time(session.elapsed()));
                let target = current.saturating_add(offset).as_millis().max(0);
                Duration::from_millis(target as u64)
            }
        };
        let target = if session.duration.is_zero() {
            position
        } else {
            position.min(session.duration)
        };
        Some(format!("seek:{}", target.as_millis()))
    }
}

type Events = mpsc::Sender<(u64, Command)>;

struct DesktopMedia {
    session: Option<Session>,
    events: mpsc::Receiver<(u64, Command)>,
    send_event: Events,
    #[cfg(target_os = "windows")]
    controls: Option<windows_controls::Controls>,
    #[cfg(target_os = "linux")]
    controls: Option<linux::Controls>,
}

impl DesktopMedia {
    fn new() -> Option<Self> {
        #[cfg(target_os = "windows")]
        unsafe {
            use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
            RoInitialize(RO_INIT_MULTITHREADED).ok()?;
        }
        let (send_event, events) = mpsc::channel(64);
        Some(Self {
            session: None,
            events,
            send_event,
            controls: None,
        })
    }

    async fn handle(&mut self, args: &Value) -> Value {
        let Some(token) = args["token"].as_u64() else {
            return json!({});
        };
        if args["op"] == "media_start" {
            return json!({ "available": self.start(token, args).await.is_some() });
        }
        let Some(session) = self.session.as_mut().filter(|s| s.token == token) else {
            return json!({});
        };
        match args["op"].as_str() {
            Some("media_update") => {
                let duration = milliseconds(&args["durationMs"]);
                let duration_changed = session.duration != duration;
                #[cfg(target_os = "linux")]
                let expected_position = session.position.saturating_add(session.elapsed());
                session.duration = duration;
                session.position = milliseconds(&args["positionMs"]);
                session.playing = args["playing"] == true;
                session.speed = args["speed"]
                    .as_f64()
                    .filter(|rate| (0.01..=100.0).contains(rate))
                    .unwrap_or(1.0);
                if let Some(controls) = &mut self.controls {
                    #[cfg(target_os = "linux")]
                    {
                        session.updated = std::time::Instant::now();
                        let jumped =
                            session.position.abs_diff(expected_position) > Duration::from_secs(1);
                        controls.update(session, duration_changed, jumped).await;
                    }
                    #[cfg(target_os = "windows")]
                    controls.update(session, duration_changed);
                }
            }
            Some("media_poll") => {
                let mut commands = Vec::new();
                while let Ok((owner, command)) = self.events.try_recv() {
                    if owner == token {
                        commands.extend(command.encode(session));
                    }
                }
                return json!({ "commands": commands });
            }
            Some("media_stop") => self.stop().await,
            _ => {}
        }
        json!({})
    }

    async fn start(&mut self, token: u64, args: &Value) -> Option<()> {
        self.stop().await;
        let session = Session {
            token,
            title: args["title"].as_str().unwrap_or_default().to_owned(),
            subtitle: args["subtitle"].as_str().unwrap_or_default().to_owned(),
            has_next: args["hasNext"] == true,
            has_prev: args["hasPrev"] == true,
            duration: Duration::ZERO,
            position: Duration::ZERO,
            playing: false,
            speed: 1.0,
            #[cfg(target_os = "linux")]
            updated: std::time::Instant::now(),
        };
        #[cfg(target_os = "windows")]
        {
            if self.controls.is_none() {
                self.controls = Some(windows_controls::Controls::attach(self.send_event.clone())?);
            }
            self.controls.as_mut()?.start(&session);
        }
        #[cfg(target_os = "linux")]
        {
            self.controls = Some(linux::Controls::start(&session, self.send_event.clone()).await?);
        }
        self.session = Some(session);
        Some(())
    }

    async fn stop(&mut self) {
        self.session = None;
        #[cfg(target_os = "linux")]
        if let Some(controls) = self.controls.take() {
            controls.stop().await;
        }
        #[cfg(target_os = "windows")]
        if let Some(controls) = &mut self.controls {
            controls.stop();
        }
        while self.events.try_recv().is_ok() {}
    }
}

fn milliseconds(value: &Value) -> Duration {
    // The backends express time in microseconds or 100ns intervals as signed integers.
    Duration::from_millis(value.as_u64().unwrap_or(0).min(i64::MAX as u64 / 10_000))
}

#[cfg(target_os = "linux")]
mod linux {
    use std::time::{Duration, Instant};

    use mpris_server::{Metadata, PlaybackStatus, Player, Time, TrackId};

    use super::{Command, Events, Session};

    pub(super) struct Controls {
        player: Player,
        track_id: TrackId,
        task: tokio::task::JoinHandle<()>,
    }

    impl Controls {
        pub(super) async fn start(session: &Session, events: Events) -> Option<Self> {
            const APP_ID: &str = "app.veylo.veylo_flutter";
            let token = session.token;
            let track_id = TrackId::try_from(format!("/app/veylo/Track/{token}")).ok()?;
            let player = Player::builder(&format!("{APP_ID}.instance_{}", std::process::id()))
                .identity("Veylo")
                .desktop_entry(APP_ID)
                .metadata(metadata(session, &track_id))
                .playback_status(PlaybackStatus::Paused)
                .can_control(true)
                .can_play(true)
                .can_pause(true)
                .can_seek(true)
                .can_go_next(session.has_next)
                .can_go_previous(session.has_prev)
                .minimum_rate(0.5)
                .maximum_rate(3.0)
                .build()
                .await
                .ok()?;

            let button = |name| {
                let events = events.clone();
                move |_: &Player| {
                    let _ = events.try_send((token, Command::Button(name)));
                }
            };
            player.connect_play(button("play"));
            player.connect_pause(button("pause"));
            player.connect_play_pause(button("toggle"));
            player.connect_stop(button("stop"));
            player.connect_next(button("next"));
            player.connect_previous(button("prev"));
            let seek_events = events.clone();
            player.connect_seek(move |_, offset| {
                let _ = seek_events.try_send((token, Command::Offset(offset)));
            });
            let current_track = track_id.clone();
            player.connect_set_position(move |_, track, position| {
                if track == &current_track && !position.is_negative() {
                    let command =
                        Command::Position(Duration::from_micros(position.as_micros() as u64));
                    let _ = events.try_send((token, command));
                }
            });

            let task = tokio::task::spawn_local(player.run());
            Some(Self {
                player,
                track_id,
                task,
            })
        }

        pub(super) async fn update(&self, session: &Session, duration_changed: bool, jumped: bool) {
            let position = time(session.position);
            self.player.set_position(position);
            let status = if session.playing {
                PlaybackStatus::Playing
            } else {
                PlaybackStatus::Paused
            };
            let _ = self.player.set_rate(session.speed).await;
            let _ = self.player.set_playback_status(status).await;
            if duration_changed {
                let _ = self
                    .player
                    .set_metadata(metadata(session, &self.track_id))
                    .await;
            }
            if jumped {
                let _ = self.player.seeked(position).await;
            }
        }

        pub(super) async fn stop(self) {
            self.task.abort();
            let _ = self.task.await;
            drop(self.player);
        }
    }

    fn metadata(session: &Session, track_id: &TrackId) -> Metadata {
        let mut metadata = Metadata::builder()
            .trackid(track_id.clone())
            .title(&session.title);
        if !session.subtitle.is_empty() {
            metadata = metadata.artist([&session.subtitle]);
        }
        if !session.duration.is_zero() {
            metadata = metadata.length(time(session.duration));
        }
        metadata.build()
    }

    pub(super) fn time(duration: Duration) -> Time {
        Time::from_micros(duration.as_micros().min(i64::MAX as u128) as i64)
    }

    impl Session {
        pub(super) fn elapsed(&self) -> Duration {
            if self.playing {
                Instant::now()
                    .duration_since(self.updated)
                    .mul_f64(self.speed)
            } else {
                Duration::ZERO
            }
        }
    }
}

#[cfg(target_os = "windows")]
mod windows_controls {
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    };

    use souvlaki::{
        MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition,
        PlatformConfig, SeekDirection,
    };
    use windows::{
        core::factory,
        Media::SystemMediaTransportControls,
        Win32::{
            Foundation::{HWND, LPARAM},
            System::WinRT::ISystemMediaTransportControlsInterop,
            UI::WindowsAndMessaging::{EnumWindows, GetClassNameW, GetWindowThreadProcessId},
        },
    };

    use super::{Command, Events, Session};

    pub(super) struct Controls {
        transport: SystemMediaTransportControls,
        controls: MediaControls,
        owner: Arc<AtomicU64>,
    }

    impl Controls {
        pub(super) fn attach(events: Events) -> Option<Self> {
            let hwnd = runner_window()?;
            let mut controls = MediaControls::new(PlatformConfig {
                display_name: "Veylo",
                dbus_name: "",
                hwnd: Some(hwnd.0),
            })
            .ok()?;
            let interop =
                factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()
                    .ok()?;
            let transport = unsafe { interop.GetForWindow(hwnd) }.ok()?;
            let owner = Arc::new(AtomicU64::new(0));
            let active = Arc::clone(&owner);
            controls
                .attach(move |event| {
                    let token = active.load(Ordering::Relaxed);
                    if token == 0 {
                        return;
                    }
                    let button = match event {
                        MediaControlEvent::Play => "play",
                        MediaControlEvent::Pause => "pause",
                        MediaControlEvent::Toggle => "toggle",
                        MediaControlEvent::Next => "next",
                        MediaControlEvent::Previous => "prev",
                        MediaControlEvent::Stop => "stop",
                        MediaControlEvent::Seek(SeekDirection::Forward) => "seek_fwd",
                        MediaControlEvent::Seek(SeekDirection::Backward) => "seek_back",
                        MediaControlEvent::SetPosition(MediaPosition(position)) => {
                            let _ = events.try_send((token, Command::Position(position)));
                            return;
                        }
                        _ => return,
                    };
                    let _ = events.try_send((token, Command::Button(button)));
                })
                .ok()?;
            Some(Self {
                transport,
                controls,
                owner,
            })
        }

        pub(super) fn start(&mut self, session: &Session) {
            self.update(session, true);
            let _ = self.transport.SetIsNextEnabled(session.has_next);
            let _ = self.transport.SetIsPreviousEnabled(session.has_prev);
            self.owner.store(session.token, Ordering::Relaxed);
            let _ = self.transport.SetIsEnabled(true);
        }

        pub(super) fn update(&mut self, session: &Session, duration_changed: bool) {
            if duration_changed {
                let _ = self.controls.set_metadata(MediaMetadata {
                    title: Some(&session.title),
                    artist: Some(&session.subtitle),
                    duration: Some(session.duration),
                    ..Default::default()
                });
            }
            let _ = self.transport.SetPlaybackRate(session.speed);
            let progress = Some(MediaPosition(session.position));
            let state = if session.playing {
                MediaPlayback::Playing { progress }
            } else {
                MediaPlayback::Paused { progress }
            };
            let _ = self.controls.set_playback(state);
        }

        pub(super) fn stop(&mut self) {
            // Keep the attachment for this HWND. Souvlaki's detach leaves its seek callback registered.
            self.owner.store(0, Ordering::Relaxed);
            let _ = self.transport.SetIsEnabled(false);
            let _ = self.controls.set_playback(MediaPlayback::Stopped);
            if let Ok(display) = self.transport.DisplayUpdater() {
                let _ = display.ClearAll();
                let _ = display.Update();
            }
        }
    }

    fn runner_window() -> Option<HWND> {
        unsafe extern "system" fn find(hwnd: HWND, output: LPARAM) -> windows::core::BOOL {
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            if pid != std::process::id() {
                return true.into();
            }
            let mut class = [0u16; 64];
            let length = unsafe { GetClassNameW(hwnd, &mut class) } as usize;
            if class[..length]
                .iter()
                .copied()
                .eq("FLUTTER_RUNNER_WIN32_WINDOW".encode_utf16())
            {
                unsafe { *(output.0 as *mut HWND) = hwnd };
                return false.into();
            }
            true.into()
        }

        let mut window = HWND::default();
        let _ = unsafe { EnumWindows(Some(find), LPARAM(&mut window as *mut HWND as isize)) };
        (!window.is_invalid()).then_some(window)
    }
}
