//! The Account & Sync section of Settings: drawn from `crate::account::AccountState`.
use super::*;
use crate::account::{copy_to_clipboard, synced_label, Busy, Panel, QrMatrix};

const OK_BG: C = C::from_rgba_premultiplied(7, 33, 18, 41);
const OK_FG: C = C::from_rgb(0x86, 0xEF, 0xAC);
const WARN_BG: C = C::from_rgba_premultiplied(44, 35, 4, 46);
const PROBLEM_FG: C = C::from_rgb(0xFF, 0xD2, 0xC8);

#[derive(Clone, Copy)]
enum Tone {
    Ok,
    Warn,
}

/// A small status capsule: "E2EE active", "Key needed", a verification code.
fn status(ui: &mut Ui, icon: Option<&'static icons::Icon>, text: &str, tone: Tone) {
    let (bg, fg) = match tone {
        Tone::Ok => (OK_BG, OK_FG),
        Tone::Warn => (WARN_BG, AMBER),
    };
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), strong(11.5), fg);
    let mark = if icon.is_some() { 12.5 + 4. } else { 0. };
    let (r, _) = ui.allocate_exact_size(
        vec2(9. + mark + galley.size().x + 9., galley.size().y + 6.),
        Sense::hover(),
    );
    let p = ui.painter();
    p.rect_filled(r, 11., bg);
    if let Some(icon) = icon {
        icons::paint(
            p,
            Rect::from_center_size(pos2(r.left() + 9. + 6.25, r.center().y), Vec2::splat(12.5)),
            icon,
            fg,
            false,
        );
    }
    p.galley(
        pos2(r.left() + 9. + mark, r.center().y - galley.size().y / 2.),
        galley,
        fg,
    );
}

/// A full-width panel let into the card (edge to edge, square): where something is entered.
fn panel(ui: &mut Ui, fill: C, add: impl FnOnce(&mut Ui)) {
    let back = ui.painter().add(Shape::Noop);
    let r = Frame::NONE
        .inner_margin(Margin {
            left: 0,
            right: 0,
            top: 18,
            bottom: 18,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        })
        .response
        .rect;
    ui.painter().set(
        back,
        Shape::rect_filled(r.expand2(vec2(CARD_SIDE, 0.)), 0, fill),
    );
}

/// A line of news under the rows: green when something worked, red when it did not.
fn strip_note(ui: &mut Ui, text: &str, ok: bool) {
    let (fill, ink, icon) = if ok {
        (OK_BG, WHITE, &icons::CHECK)
    } else {
        (
            C::from_rgba_premultiplied(36, 15, 13, 36),
            PROBLEM_FG,
            &icons::ALERT,
        )
    };
    let icon_ink = if ok { OK_FG } else { PROBLEM_FG };
    panel(ui, fill, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.;
            let (r, _) = ui.allocate_exact_size(Vec2::splat(17.), Sense::hover());
            icons::paint(ui.painter(), r, icon, icon_ink, false);
            ui.add(egui::Label::new(RichText::new(text).size(13.5).color(ink)).wrap());
        });
    });
}

/// A secret in a dark monospace box (masked unless revealed by the caller).
fn mono(ui: &mut Ui, text: &str) {
    Frame::NONE
        .fill(C::from_black_alpha(115))
        .stroke(Stroke::new(1.0_f32, edge()))
        .corner_radius(14)
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(
                egui::Label::new(
                    RichText::new(text)
                        .font(FontId::monospace(13.5))
                        .color(WHITE),
                )
                .wrap(),
            );
        });
}

/// Google's own light button: white, a thin grey edge, the four-colour mark, dark type.
fn google_button(ui: &mut Ui, label: &str) -> Response {
    let ink = C::from_rgb(0x1F, 0x1F, 0x1F);
    let text = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(14.), ink);
    let (r, resp) = ui.allocate_exact_size(
        vec2(12. + 20. + 10. + text.size().x + 14., 40.),
        Sense::click(),
    );
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), label));
    if ui.is_rect_visible(r) {
        let dim = if ui.is_enabled() { 1. } else { 0.55 };
        let hot = ui.ctx().animate_bool_with_time(
            resp.id.with("hot"),
            resp.hovered() || resp.has_focus(),
            ui.style().animation_time,
        );
        let p = ui.painter();
        p.rect_filled(
            r,
            20.,
            C::WHITE
                .lerp_to_gamma(C::from_rgb(0xF2, 0xF2, 0xF2), hot)
                .gamma_multiply(dim),
        );
        p.rect_stroke(
            r,
            20.,
            Stroke::new(1.0_f32, C::from_rgb(0x74, 0x77, 0x75)),
            StrokeKind::Inside,
        );
        let c = pos2(r.left() + 12. + 10., r.center().y);
        let rad = 6.6;
        let arc = |from: f32, to: f32, colour: C| {
            let pts: Vec<Pos2> = (0..=16)
                .map(|i| {
                    let t = (from + (to - from) * i as f32 / 16.).to_radians();
                    c + vec2(t.cos(), t.sin()) * rad
                })
                .collect();
            p.add(Shape::line(
                pts,
                Stroke::new(3.2_f32, colour.gamma_multiply(dim)),
            ));
        };
        arc(-150., -42., C::from_rgb(0xEA, 0x43, 0x35));
        arc(150., 212., C::from_rgb(0xFB, 0xBC, 0x05));
        arc(28., 152., C::from_rgb(0x34, 0xA8, 0x53));
        arc(-8., 30., C::from_rgb(0x42, 0x85, 0xF4));
        p.line_segment(
            [c + vec2(0.2, 0.), c + vec2(rad + 1.5, 0.)],
            Stroke::new(3.0_f32, C::from_rgb(0x42, 0x85, 0xF4).gamma_multiply(dim)),
        );
        p.galley_with_override_text_color(
            pos2(r.left() + 42., r.center().y - text.size().y / 2.),
            text,
            ink.gamma_multiply(dim),
        );
        if resp.has_focus() {
            ring(p, r, 20.);
        }
    }
    resp
}

/// A QR code on a white tile, each module a whole number of screen pixels so it stays crisp.
fn qr_tile(ui: &mut Ui, qr: &QrMatrix, side: f32) {
    let (r, resp) = ui.allocate_exact_size(Vec2::splat(side), Sense::hover());
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Image, true, "Sign-in QR code"));
    let p = ui.painter();
    p.rect_filled(r, 16., C::WHITE);
    let inner = r.shrink(8.);
    let ppp = ui.ctx().pixels_per_point();
    // Two light modules of quiet zone inside the tile's own white margin.
    let total = (qr.width + 4) as f32;
    let px = ((inner.width() * ppp) / total).floor().max(1.);
    let m = px / ppp;
    let size = m * total;
    let snap = |v: f32| (v * ppp).round() / ppp;
    let origin = pos2(
        snap(inner.center().x - size / 2.),
        snap(inner.center().y - size / 2.),
    );
    for (row, col, len) in qr.runs() {
        let at = origin + vec2((col + 2) as f32 * m, (row + 2) as f32 * m);
        p.rect_filled(
            Rect::from_min_size(at, vec2(len as f32 * m, m)),
            0,
            C::BLACK,
        );
    }
}

impl App {
    pub(super) fn account_section(&mut self, ui: &mut Ui) {
        group(ui, Some(&icons::USERS), "Account & Sync", None);
        ui.add_space(5.);
        card(ui, |ui| self.account_body(ui));
    }

    fn account_body(&mut self, ui: &mut Ui) {
        let a = &mut self.account;
        if !a.snap.available {
            row(
                ui,
                "account-off",
                "Accounts aren't set up in this build",
                "This build was made without the account service's values, so sign-in and sync are off. Your library stays on this device.",
                |_| {},
            );
        } else if a.signed_in() {
            self.signed_in_rows(ui);
        } else {
            self.signed_out_rows(ui);
        }
        let a = &mut self.account;
        if let Some(problem) = a.problem.clone() {
            strip_note(ui, &problem, false);
        } else if let Some(note) = a.waiting_note.clone().or_else(|| a.note.clone()) {
            strip_note(ui, &note, a.waiting_note.is_none());
        }
    }

    fn signed_in_rows(&mut self, ui: &mut Ui) {
        let a = &mut self.account;
        let busy = a.busy;
        // The hero: who is signed in, how, and when this device last synced.
        let name = a.display_name();
        let sub = {
            let mut parts = vec![a.provider_label().to_owned()];
            let email = a.display_email();
            if !email.is_empty() && email != name {
                parts.push(email);
            }
            parts.push(synced_label(a.snap.last_synced, backend::now_secs()));
            parts.join(" \u{b7} ")
        };
        let key_needed = a.snap.key_needed;
        split(
            ui,
            "account-hero",
            16.,
            |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 14.;
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(44.), Sense::hover());
                    let p = ui.painter();
                    p.circle_filled(r.center(), 22., MIST.gamma_multiply(0.22));
                    p.circle_stroke(
                        r.center(),
                        21.5,
                        Stroke::new(1.0_f32, MIST.gamma_multiply(0.55)),
                    );
                    let initial: String = name
                        .chars()
                        .next()
                        .map(|c| c.to_uppercase().collect())
                        .unwrap_or_default();
                    p.text(
                        r.center(),
                        Align2::CENTER_CENTER,
                        initial,
                        display(19.),
                        WHITE,
                    );
                    ui.vertical(|ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(8., 4.);
                            ui.label(RichText::new(&name).font(strong(15.5)).color(WHITE));
                            if key_needed {
                                status(ui, Some(&icons::ALERT), "Key needed", Tone::Warn);
                            } else {
                                status(ui, Some(&icons::LOCK), "E2EE active", Tone::Ok);
                            }
                        });
                        ui.add_space(3.);
                        ui.add(egui::Label::new(RichText::new(&sub).size(13.5).color(GREY)).wrap());
                    });
                });
            },
            |ui| {
                ui.spacing_mut().item_spacing.x = 8.;
                let reveal = if a.show_email {
                    "Hide email"
                } else {
                    "Show email"
                };
                if activate(pill(ui, MIST, Pill::new(reveal).size(Size::Small))) {
                    a.show_email = !a.show_email;
                }
                let label = if busy == Some(Busy::Sync) {
                    "Syncing\u{2026}"
                } else {
                    "Sync now"
                };
                if ui
                    .add_enabled_ui(busy.is_none(), |ui| {
                        activate(pill(ui, MIST, small(label, &icons::REFRESH)))
                    })
                    .inner
                {
                    a.sync_now();
                }
            },
        );
        rule(ui);
        // The end-to-end encryption key.
        let about = if key_needed {
            "This account has encrypted cloud data (library, settings and add-ons) from another device. Enter its Recovery Key below to unlock and install them here."
        } else {
            "Library, progress, likes, preferences and add-ons are AES-256-GCM encrypted on this device. Keep a copy of your Recovery Key for new devices."
        };
        let shown = a.recovery_shown();
        row(
            ui,
            "account-key",
            "End-to-end encryption key",
            about,
            |ui| {
                ui.spacing_mut().item_spacing.x = 8.;
                if shown.is_some() {
                    let label = if a.show_key { "Hide" } else { "Reveal" };
                    if activate(pill(ui, MIST, small(label, &icons::LOCK))) {
                        a.show_key = !a.show_key;
                    }
                    if activate(pill(ui, MIST, small("Copy", &icons::COPY))) {
                        if let Some(code) = a.recovery_code() {
                            if copy_to_clipboard(ui.ctx(), "Veylo Recovery Key", &code) {
                                a.note =
                                    Some("Recovery Key copied. Keep it somewhere safe.".into());
                            } else {
                                a.problem = Some("Couldn't copy to the clipboard.".into());
                            }
                        }
                    }
                }
            },
        );
        if let Some(text) = &shown {
            mono(ui, text);
            ui.add_space(15.);
        }
        if key_needed {
            panel(ui, C::from_black_alpha(56), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8., 8.);
                    let w = (ui.available_width() - 160.).clamp(180., 380.);
                    let (f, _) = field(
                        ui,
                        Id::new("account-recovery"),
                        &mut a.recovery_input,
                        "Recovery Key (VEYLO-\u{2026})",
                        true,
                        w,
                        None,
                        None,
                    );
                    #[cfg(target_os = "android")]
                    if activate(pill(ui, MIST, small("Paste", &icons::COPY))) {
                        if let Some(text) = crate::account::paste_from_clipboard() {
                            a.recovery_input = text.trim().to_owned();
                            a.problem = None;
                        } else {
                            a.problem = Some("Clipboard is empty.".into());
                        }
                    }
                    let label = if busy == Some(Busy::Recovery) {
                        "Unlocking\u{2026}"
                    } else {
                        "Unlock & sync"
                    };
                    let ready = busy.is_none() && !a.recovery_input.trim().is_empty();
                    let hit = ui
                        .add_enabled_ui(ready, |ui| {
                            activate(pill(
                                ui,
                                MIST,
                                small(label, &icons::UNLOCK).look(Look::Accent),
                            ))
                        })
                        .inner;
                    if hit || (ready && f.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))) {
                        a.apply_recovery();
                    }
                });
            });
        }
        rule(ui);
        // Answering another device's code or web sign-in link.
        let sending = a.panel == Panel::Sender;
        row(
            ui,
            "account-send",
            "Sign in another device",
            "On the other device choose Link from Veylo (or copy its sign-in link), then enter it here to transfer your account, Recovery Key and add-ons.",
            |ui| {
                if activate(pill(ui, MIST, small("Enter code", &icons::GRID).on(sending))) {
                    a.open(Panel::Sender);
                }
            },
        );
        if a.panel == Panel::Sender {
            panel(ui, C::from_black_alpha(56), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8., 8.);
                    let w = (ui.available_width() - 150.).clamp(180., 380.);
                    let (f, _) = field(
                        ui,
                        Id::new("account-link"),
                        &mut a.link_input,
                        "Sign-in code or link",
                        true,
                        w,
                        None,
                        None,
                    );
                    if f.changed() {
                        a.checked = None;
                    }
                    #[cfg(target_os = "android")]
                    if activate(pill(ui, MIST, small("Paste", &icons::COPY))) {
                        if let Some(text) = crate::account::paste_from_clipboard() {
                            a.link_input = text.trim().to_owned();
                            a.checked = None;
                            a.check_code();
                        } else {
                            a.problem = Some("Clipboard is empty.".into());
                        }
                    }
                    let ready = !a.link_input.trim().is_empty();
                    let hit = ui
                        .add_enabled_ui(ready && busy.is_none(), |ui| {
                            activate(pill(ui, MIST, small("Check code", &icons::CHECK)))
                        })
                        .inner;
                    if hit || (ready && f.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))) {
                        a.check_code();
                    }
                });
                if let Some(checked) = a.checked.clone() {
                    ui.add_space(12.);
                    status(
                        ui,
                        Some(&icons::LOCK),
                        &format!("Verification code: {}", checked.check_code),
                        Tone::Ok,
                    );
                    ui.add_space(8.);
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "Confirm that the other device shows {}. This shares your session, encryption key and add-ons with it.",
                                checked.check_code
                            ))
                            .size(13.5)
                            .color(GREY),
                        )
                        .wrap(),
                    );
                    ui.add_space(10.);
                    let label = if busy == Some(Busy::Answer) {
                        "Confirming\u{2026}"
                    } else {
                        "Confirm"
                    };
                    if ui
                        .add_enabled_ui(busy.is_none(), |ui| {
                            activate(pill(
                                ui,
                                MIST,
                                small(label, &icons::CHECK).look(Look::Accent),
                            ))
                        })
                        .inner
                    {
                        a.confirm_code();
                    }
                }
            });
        }
        rule(ui);
        // Leaving: signing out keeps the library; deleting takes the cloud copy too.
        row(
            ui,
            "account-session",
            "Session & cloud data",
            "Signing out keeps your library on this device. Deleting removes your account and all its encrypted cloud data.",
            |ui| {
                ui.spacing_mut().item_spacing.x = 8.;
                let idle = busy.is_none();
                // A television asks in the middle of the screen first (see `tv_confirm`): a
                // stray OK must not sign out or delete.
                let tv = crate::is_tv();
                match tv_confirm::take_answer(ui.ctx(), "sign-out") {
                    Some(true) if idle => a.sign_out(),
                    _ => {}
                }
                match tv_confirm::take_answer(ui.ctx(), "delete-account") {
                    Some(true) if idle => {
                        a.confirm_delete = true;
                        a.delete_account();
                    }
                    Some(_) => a.confirm_delete = false,
                    None => {}
                }
                if ui.add_enabled_ui(idle, |ui| activate(pill(ui, MIST, Pill::new("Sign out").size(Size::Small)))).inner {
                    if tv {
                        tv_confirm::ask(
                            ui.ctx(),
                            tv_confirm::Ask::new("sign-out", "Sign out?", "Sign out")
                                .note("Your library stays on this device."),
                        );
                    } else {
                        a.sign_out();
                    }
                }
                if tv && !a.confirm_delete {
                    if ui.add_enabled_ui(idle, |ui| activate(pill(ui, MIST, small("Delete account", &icons::TRASH).look(Look::Danger)))).inner {
                        tv_confirm::ask(
                            ui.ctx(),
                            tv_confirm::Ask::new("delete-account", "Delete your account?", "Delete account")
                                .note("Your account and all its encrypted cloud data are removed for good. The library on this device stays.")
                                .no("Keep account"),
                        );
                    }
                } else if a.confirm_delete {
                    let label = if busy == Some(Busy::Delete) { "Deleting\u{2026}" } else { "Confirm delete" };
                    if ui.add_enabled_ui(idle, |ui| activate(confirm(ui, label))).inner {
                        a.delete_account();
                    }
                    if activate(orb(ui, MIST, &icons::CLOSE, "Keep account", Orb { size: 36., ..Default::default() })) {
                        a.confirm_delete = false;
                    }
                } else if ui.add_enabled_ui(idle, |ui| activate(pill(ui, MIST, small("Delete account", &icons::TRASH).look(Look::Danger)))).inner {
                    a.delete_account();
                }
            },
        );
    }

    fn signed_out_rows(&mut self, ui: &mut Ui) {
        let a = &mut self.account;
        let busy = a.busy;
        let tv = crate::is_tv();
        ui.add_space(16.);
        ui.add(
            egui::Label::new(
                RichText::new("Sign in to end-to-end encrypt and sync your library, progress, likes, preferences and add-ons across devices.")
                    .font(FontId::proportional(13.))
                    .line_height(Some(19.))
                    .color(GREY),
            )
            .wrap(),
        );
        ui.add_space(12.);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8., 8.);
            let web_active = a.panel == Panel::Web;
            let primary_busy = busy == Some(Busy::Web);
            if tv {
                let label = if primary_busy {
                    "Preparing QR\u{2026}"
                } else if web_active {
                    "Waiting for phone\u{2026}"
                } else {
                    "Sign in with phone"
                };
                if activate(pill(
                    ui,
                    MIST,
                    small(label, &icons::GRID).look(Look::Accent).on(web_active),
                )) {
                    a.open(Panel::Web);
                }
            } else if cfg!(target_os = "android") && a.snap.google {
                let gbusy = busy == Some(Busy::Google);
                let label = if gbusy {
                    "Signing in\u{2026}"
                } else {
                    "Sign in with Google"
                };
                if ui
                    .add_enabled_ui(busy.is_none(), |ui| activate(google_button(ui, label)))
                    .inner
                {
                    #[cfg(target_os = "android")]
                    a.google_native();
                }
                let web_label = if primary_busy {
                    "Opening browser\u{2026}"
                } else if web_active {
                    "Finish in browser\u{2026}"
                } else {
                    "Browser / Email"
                };
                if ui
                    .add_enabled_ui(!primary_busy && !gbusy, |ui| {
                        activate(pill(ui, MIST, small(web_label, &icons::PEN).on(web_active)))
                    })
                    .inner
                {
                    if web_active {
                        a.reopen_web_sign_in();
                    } else {
                        a.start_web_sign_in(true);
                    }
                }
                if web_active
                    && activate(orb(
                        ui,
                        MIST,
                        &icons::CLOSE,
                        "Cancel sign-in",
                        Orb {
                            size: 36.,
                            ..Default::default()
                        },
                    ))
                {
                    a.cancel_offer();
                }
            } else if a.snap.google {
                let label = if primary_busy {
                    "Opening browser\u{2026}"
                } else if web_active {
                    "Finish in browser\u{2026}"
                } else {
                    "Sign in with Google"
                };
                if ui
                    .add_enabled_ui(!primary_busy, |ui| activate(google_button(ui, label)))
                    .inner
                {
                    if web_active {
                        a.reopen_web_sign_in();
                    } else {
                        a.start_web_sign_in(true);
                    }
                }
                if web_active
                    && activate(orb(
                        ui,
                        MIST,
                        &icons::CLOSE,
                        "Cancel sign-in",
                        Orb {
                            size: 36.,
                            ..Default::default()
                        },
                    ))
                {
                    a.cancel_offer();
                }
            } else {
                let label = if primary_busy {
                    "Opening browser\u{2026}"
                } else if web_active {
                    "Finish in browser\u{2026}"
                } else {
                    "Sign in in browser"
                };
                if ui
                    .add_enabled_ui(!primary_busy, |ui| {
                        activate(pill(
                            ui,
                            MIST,
                            Pill::new(label)
                                .size(Size::Small)
                                .look(Look::Accent)
                                .on(web_active),
                        ))
                    })
                    .inner
                {
                    if web_active {
                        a.reopen_web_sign_in();
                    } else {
                        a.start_web_sign_in(true);
                    }
                }
                if web_active
                    && activate(orb(
                        ui,
                        MIST,
                        &icons::CLOSE,
                        "Cancel sign-in",
                        Orb {
                            size: 36.,
                            ..Default::default()
                        },
                    ))
                {
                    a.cancel_offer();
                }
            }
            if activate(pill(
                ui,
                MIST,
                small("Link from Veylo", &icons::GRID).on(a.panel == Panel::Code),
            )) {
                a.open(Panel::Code);
            }
            if !tv
                && !cfg!(target_os = "android")
                && activate(pill(
                    ui,
                    MIST,
                    small("Email & password", &icons::PEN).on(a.panel == Panel::Email),
                ))
            {
                a.open(Panel::Email);
            }
        });
        ui.add_space(16.);
        match a.panel {
            Panel::Web => self.web_sign_in_panel(ui),
            Panel::Email => panel(ui, C::from_black_alpha(56), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(10., 10.);
                    let w = ((ui.available_width() - 10.) / 2.).clamp(180., 280.);
                    field(
                        ui,
                        Id::new("account-email"),
                        &mut a.email,
                        "Email",
                        false,
                        w,
                        None,
                        None,
                    );
                    let (pw, _) = field(
                        ui,
                        Id::new("account-password"),
                        &mut a.password,
                        "Password",
                        true,
                        w,
                        None,
                        None,
                    );
                    let enter = pw.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    let ready =
                        busy.is_none() && !a.email.trim().is_empty() && !a.password.is_empty();
                    ui.end_row();
                    let label = if busy == Some(Busy::SignIn) {
                        "Signing in\u{2026}"
                    } else {
                        "Sign in"
                    };
                    if ui
                        .add_enabled_ui(ready, |ui| {
                            activate(pill(
                                ui,
                                MIST,
                                Pill::new(label).size(Size::Small).look(Look::Accent),
                            ))
                        })
                        .inner
                        || (ready && enter)
                    {
                        a.email_sign_in(false);
                    }
                    let label = if busy == Some(Busy::SignUp) {
                        "Creating\u{2026}"
                    } else {
                        "Create account"
                    };
                    if ui
                        .add_enabled_ui(ready, |ui| {
                            activate(pill(ui, MIST, Pill::new(label).size(Size::Small)))
                        })
                        .inner
                    {
                        a.email_sign_in(true);
                    }
                    let forgot = ui.add_enabled(
                        busy.is_none(),
                        egui::Button::new(
                            RichText::new("Forgot password?")
                                .font(strong(13.5))
                                .color(GREY),
                        )
                        .frame(false),
                    );
                    if activate(forgot) {
                        a.reset_password();
                    }
                });
            }),
            Panel::Code => self.code_panel(ui),
            _ => {}
        }
    }

    /// Unified browser & phone-QR sign-in panel (zero loopback; works on desktop, Android, and TV).
    fn web_sign_in_panel(&mut self, ui: &mut Ui) {
        let a = &mut self.account;
        let busy = a.busy;
        let tv = crate::is_tv();
        panel(ui, C::from_black_alpha(56), |ui| {
            let Some(shown) = &a.shown else {
                let words = if busy == Some(Busy::Web) {
                    "Preparing sign-in\u{2026}"
                } else {
                    "Sign-in didn't start."
                };
                ui.label(RichText::new(words).size(13.5).color(GREY));
                if busy.is_none() {
                    ui.add_space(10.);
                    if activate(pill(ui, MIST, small("Try again", &icons::REFRESH))) {
                        a.start_web_sign_in(!tv);
                    }
                }
                return;
            };
            let side = if tv { 240. } else { 168. };
            let check = shown.check.clone();
            let link = shown.share_text().to_owned();
            let qr = shown.qr.clone();
            let mut words = |ui: &mut Ui| {
                let instructions = if tv {
                    "Scan this QR code with your phone camera, check that the verification code matches, and sign in with Google or email. This TV signs in automatically."
                } else {
                    "Finish signing in with Google or email in your browser — or scan this QR code with your phone camera. Veylo signs in automatically as soon as you return."
                };
                ui.add(
                    egui::Label::new(
                        RichText::new(instructions)
                            .size(13.5)
                            .line_height(Some(19.5))
                            .color(GREY),
                    )
                    .wrap(),
                );
                ui.add_space(10.);
                status(
                    ui,
                    Some(&icons::LOCK),
                    &format!("Verification code: {check}"),
                    Tone::Ok,
                );
                ui.add_space(12.);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8., 8.);
                    if !tv
                        && activate(pill(
                            ui,
                            MIST,
                            Pill::new("Open browser")
                                .size(Size::Small)
                                .look(Look::Accent),
                        ))
                    {
                        a.reopen_web_sign_in();
                    }
                    if !tv && activate(pill(ui, MIST, small("Copy link", &icons::COPY))) {
                        if copy_to_clipboard(ui.ctx(), "Veylo sign-in link", &link) {
                            a.note = Some(
                                "Sign-in link copied. Open it in any browser to finish.".into(),
                            );
                        } else {
                            a.problem = Some("Couldn't copy to the clipboard.".into());
                        }
                    }
                    if activate(pill(ui, MIST, small("New code", &icons::REFRESH))) {
                        a.start_web_sign_in(!tv);
                    }
                    if activate(pill(ui, MIST, Pill::new("Cancel").size(Size::Small))) {
                        a.cancel_offer();
                    }
                });
            };
            let wide = ui.available_width() >= side + 265.;
            if wide {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 20.;
                    if let Some(qr) = &qr {
                        qr_tile(ui, qr, side);
                    }
                    ui.vertical(|ui| words(ui));
                });
            } else {
                if let Some(qr) = &qr {
                    qr_tile(ui, qr, side);
                    ui.add_space(16.);
                }
                words(ui);
            }
        });
    }

    /// This device's Veylo-to-Veylo link code, as a QR code and as text, while it waits for a
    /// signed-in Veylo device (transfers session, E2EE Recovery Key and add-ons automatically).
    fn code_panel(&mut self, ui: &mut Ui) {
        let a = &mut self.account;
        let busy = a.busy;
        panel(ui, C::from_black_alpha(56), |ui| {
            let Some(shown) = &a.shown else {
                let words = if busy == Some(Busy::Offer) {
                    "Making a sign-in code\u{2026}"
                } else {
                    "No sign-in code yet."
                };
                ui.label(RichText::new(words).size(13.5).color(GREY));
                if busy.is_none() {
                    ui.add_space(10.);
                    if activate(pill(ui, MIST, small("New code", &icons::REFRESH))) {
                        a.new_code();
                    }
                }
                return;
            };
            let side = if crate::is_tv() { 240. } else { 176. };
            let check = shown.check.clone();
            let code = shown.code().to_owned();
            let qr = shown.qr.clone();
            let show_code = a.show_code || crate::is_tv();
            let mut words = |ui: &mut Ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new("On a signed-in Veylo device, open Settings > Account & Sync > Sign in another device. Scan or enter this code to transfer your account, Recovery Key and add-ons automatically.")
                            .font(FontId::proportional(13.))
                            .line_height(Some(19.))
                            .color(GREY),
                    )
                    .wrap(),
                );
                ui.add_space(10.);
                status(
                    ui,
                    Some(&icons::LOCK),
                    &format!("Verification code: {check}"),
                    Tone::Ok,
                );
                ui.add_space(10.);
                mono(
                    ui,
                    &if show_code {
                        code.clone()
                    } else {
                        crate::account::mask_secret(&code)
                    },
                );
                ui.add_space(10.);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8., 8.);
                    if !crate::is_tv() {
                        let label = if a.show_code {
                            "Hide sign-in code"
                        } else {
                            "Show sign-in code"
                        };
                        if activate(pill(ui, MIST, Pill::new(label).size(Size::Small))) {
                            a.show_code = !a.show_code;
                        }
                    }
                    if !crate::is_tv() && activate(pill(ui, MIST, small("Copy", &icons::COPY))) {
                        if copy_to_clipboard(ui.ctx(), "Veylo sign-in code", &code) {
                            a.note = Some("Sign-in code copied.".into());
                        } else {
                            a.problem = Some("Couldn't copy to the clipboard.".into());
                        }
                    }
                    if activate(pill(ui, MIST, small("New code", &icons::REFRESH))) {
                        a.new_code();
                    }
                    if activate(pill(ui, MIST, Pill::new("Cancel").size(Size::Small))) {
                        a.cancel_offer();
                    }
                });
            };
            let wide = ui.available_width() >= side + 265.;
            if wide {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 20.;
                    if let Some(qr) = &qr {
                        qr_tile(ui, qr, side);
                    }
                    ui.vertical(|ui| words(ui));
                });
            } else {
                if let Some(qr) = &qr {
                    qr_tile(ui, qr, side);
                    ui.add_space(16.);
                }
                words(ui);
            }
        });
    }
}
