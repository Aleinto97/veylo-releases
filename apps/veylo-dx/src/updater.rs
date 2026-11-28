//! Updates from the public releases repo, on Windows, macOS, Linux and Android. At launch Veylo asks
//! GitHub for the latest release; a newer one shows a notice, and Update downloads and installs it:
//! desktop platforms swap the files and restart, Android hands the APK to the system installer.
//! The check, verified download and desktop install live in updater/release.rs, shared with the
//! Flutter app; this file is DX's notice and Android's JNI hand-off.
//! Only public release metadata is fetched: no account, key or setting is ever sent.
use crate::icons;
#[cfg(target_os = "android")]
use anyhow::{anyhow, Result};
use dioxus::prelude::*;

mod release;
pub use release::*;

#[cfg(target_os = "android")]
pub async fn install(release: Release) -> Result<Outcome> {
    let apk = download_apk(&release).await?;
    let status = crate::backend::on_runtime(async move {
        tokio::task::spawn_blocking(move || crate::android::install_update(&apk))
            .await
            .map_err(|_| anyhow!("Installer task failed"))?
    }).await??;
    match status.as_str() {
        "permission" => Ok(Outcome::NeedsPermission),
        _ => Ok(Outcome::Installing),
    }
}

#[derive(Clone, PartialEq)]
enum Step { Offer, Later, Working, Permission, Failed(String) }

/// "Veylo x.y is available" with Update, above the player's status toast.
#[component]
pub fn UpdateNotice() -> Element {
    let latest = use_resource(|| async { check().await });
    let mut step = use_signal(|| Step::Offer);
    let Some(Some(release)) = latest() else { return rsx! {} };
    let working = step() == Step::Working;
    let (icon_warn, line, action) = match step() {
        Step::Failed(error) => (true, error, "Try again"),
        Step::Permission => (false, "Allow Veylo to install updates, then press Update again".to_owned(), "Update"),
        Step::Working => (false, format!("Downloading Veylo {}…", release.version), "Updating…"),
        _ => (false, format!("Veylo {} is available", release.version), "Update"),
    };
    rsx! {
        if step() != Step::Later {
            div { class: "toast glass update-toast", role: "status",
                span { class: if icon_warn { "warn-icon" } else { "lamp" }, if icon_warn { icons::Alert {} } else { icons::Refresh {} } }
                span { class: "toast-title", "{line}" }
                button { class: "pill accent", disabled: working,
                    onclick: move |_| {
                        let release = release.clone();
                        step.set(Step::Working);
                        spawn(async move {
                            match install(release).await {
                                Ok(Outcome::NeedsPermission) => step.set(Step::Permission),
                                // Android's installer takes over the screen; the notice steps aside.
                                Ok(Outcome::Installing) => step.set(Step::Later),
                                Err(e) => step.set(Step::Failed(format!("{e}"))),
                            }
                        });
                    },
                    if working { span { class: "spinner", aria_hidden: "true" } }
                    span { "{action}" }
                }
                if !working { icons::IconButton { label: "Later", onclick: move |_| step.set(Step::Later), icons::Close {} } }
            }
        }
    }
}
