//! Android's own sheet to sign in with Google (from 14 on: its `CredentialManager`, and nothing of Google's in Veylo).
//! There is one answer, which is asked for: [`answer`].

use std::sync::{Mutex, PoisonError};

use veylo_base::error::{Context, Result};
use veylo_base::java::{self, on_main, sdk, Door, Java, Object};

#[derive(Debug, PartialEq)]
pub enum Answer {
    /// Who it is, by Google's word.
    Token(String),
    Cancelled,
    /// Not here: the browser can.
    InBrowser,
    Failed(String),
}
struct Asked {
    /// Each time somebody asks it is another one: a late answer to the one before is none.
    which: u64,
    answer: Option<Answer>,
    /// Who hears it.
    hears: Option<Door>,
}
static ASKED: Mutex<Asked> = Mutex::new(Asked {
    which: 0,
    answer: None,
    hears: None,
});
fn asked<T>(change: impl FnOnce(&mut Asked) -> T) -> T {
    change(&mut ASKED.lock().unwrap_or_else(PoisonError::into_inner))
}
fn say(which: u64, answer: Answer) {
    asked(|asked| {
        if asked.which == which {
            asked.answer = Some(answer);
        }
    });
}
/// The answer, once.
pub fn answer() -> Option<Answer> {
    asked(|asked| asked.answer.take())
}

/// Opens the sheet.
pub fn google(client: &str) {
    let which = asked(|asked| {
        asked.which += 1;
        asked.answer = None;
        asked.which
    });
    let client = client.trim().to_owned();
    if sdk() < 34 {
        return say(which, Answer::InBrowser);
    }
    on_main(move || begin(which, client, false));
}

const KIND: &str = "com.google.android.libraries.identity.googleid.TYPE_GOOGLE_ID_TOKEN_CREDENTIAL";
macro_rules! key {
    ($name:literal) => {
        concat!("com.google.android.libraries.identity.googleid.", $name)
    };
}

/// `is_button`: with the sheet of a "Sign in with Google" button, which also adds an account.
fn begin(which: u64, client: String, is_button: bool) {
    let begun = java::with(|java| {
        let manager = java.service("credential")?;
        let wishes = || {
            let all = java.make("android/os/Bundle.<init>()V", &[])?;
            let word = |name: &str, says: &str| -> Result<()> {
                let put = "android/os/BaseBundle.putString(Ljava/lang/String;Ljava/lang/String;)V";
                let with = [java.text(name)?.into(), java.text(says)?.into()];
                java.call(all, put, &with).map(|_| ())
            };
            let truth = |name: &str, is: bool| -> Result<()> {
                let put = "android/os/BaseBundle.putBoolean(Ljava/lang/String;Z)V";
                java.call(all, put, &[java.text(name)?.into(), is.into()])
                    .map(|_| ())
            };
            if is_button {
                word(key!("siwg.BUNDLE_KEY_SERVER_CLIENT_ID"), &client)?;
                truth(key!("siwg.BUNDLE_KEY_AUTO_SELECT_ENABLED"), true)?;
                let kind = key!("TYPE_GOOGLE_ID_TOKEN_SIWG_CREDENTIAL");
                word(key!("BUNDLE_KEY_GOOGLE_ID_TOKEN_SUBTYPE"), kind)?;
            } else {
                word(key!("BUNDLE_KEY_SERVER_CLIENT_ID"), &client)?;
                truth(key!("BUNDLE_KEY_FILTER_BY_AUTHORIZED_ACCOUNTS"), false)?;
                truth(key!("BUNDLE_KEY_REQUEST_VERIFIED_PHONE_NUMBER"), false)?;
                truth(key!("BUNDLE_KEY_AUTO_SELECT_ENABLED"), false)?;
            }
            Ok::<_, veylo_base::error::Error>(all)
        };
        let option = "34 android/credentials/CredentialOption$Builder.<init>(Ljava/lang/String;\
                      Landroid/os/Bundle;Landroid/os/Bundle;)V";
        let with = [java.text(KIND)?.into(), wishes()?.into(), wishes()?.into()];
        let option = java.make(option, &with)?;
        let own = "34 android/credentials/CredentialOption$Builder.setIsSystemProviderRequired(Z)\
                   Landroid/credentials/CredentialOption$Builder;";
        java.call(option, own, &[true.into()])?;
        let build = "34 android/credentials/CredentialOption$Builder.build()\
                     Landroid/credentials/CredentialOption;";
        let option = java.call(option, build, &[])?;
        let request = "34 android/credentials/GetCredentialRequest$Builder.<init>(\
                       Landroid/os/Bundle;)V";
        let none = java.make("android/os/Bundle.<init>()V", &[])?;
        let request = java.make(request, &[none.into()])?;
        let add = "34 android/credentials/GetCredentialRequest$Builder.addCredentialOption(\
                   Landroid/credentials/CredentialOption;)\
                   Landroid/credentials/GetCredentialRequest$Builder;";
        java.call(request, add, &[option])?;
        let build = "34 android/credentials/GetCredentialRequest$Builder.build()\
                     Landroid/credentials/GetCredentialRequest;";
        let request = java.call(request, build, &[])?;

        let client = client.clone();
        let hears = Door::new(
            java,
            &["31 android/os/OutcomeReceiver"],
            move |java, name, with| {
                match (name, with) {
                    ("onResult", [answer]) => {
                        let token = answer.map_or(Ok(None), |answer| token(java, answer));
                        let failed = || tr!("Google did not return an account").to_owned();
                        say(
                            which,
                            match token {
                                Ok(Some(token)) => Answer::Token(token),
                                Ok(None) => Answer::Failed(failed()),
                                Err(why) => Answer::Failed(format!("{why:#}")),
                            },
                        );
                    }
                    ("onError", [error]) => refused(java, *error, which, &client, is_button)?,
                    _ => {}
                }
                Ok(None)
            },
        )?;
        let activity = java.activity()?;
        let here = "28 android/content/Context.getMainExecutor()Ljava/util/concurrent/Executor;";
        let here = java.call(activity, here, &[])?;
        let stop = java.make("android/os/CancellationSignal.<init>()V", &[])?;
        let get = "34 android/credentials/CredentialManager.getCredential(\
                   Landroid/content/Context;Landroid/credentials/GetCredentialRequest;\
                   Landroid/os/CancellationSignal;Ljava/util/concurrent/Executor;\
                   Landroid/os/OutcomeReceiver;)V";
        let hearing = hears.get(java)?;
        // (The one before is dropped once nothing is held any more.)
        let _before = asked(|asked| asked.hears.replace(hears));
        let with = [activity.into(), request, stop.into(), here, hearing.into()];
        java.call(manager, get, &with).map(|_| ())
    });
    if let Err(why) = begun {
        eprintln!("Android's own sign-in: {why:#}");
        say(which, Answer::InBrowser);
    }
}
/// Whose word it is, if it is one of Google's.
fn token(java: Java<'_>, answer: Object<'_>) -> Result<Option<String>> {
    let is = "34 android/credentials/GetCredentialResponse.getCredential()\
              Landroid/credentials/Credential;";
    let is = java.call(answer, is, &[])?.object().context("nobody")?;
    let kind = "34 android/credentials/Credential.getType()Ljava/lang/String;";
    let kind = java.read_value(java.call(is, kind, &[])?);
    if kind.as_deref() != Some(KIND) {
        return Ok(None);
    }
    let data = "34 android/credentials/Credential.getData()Landroid/os/Bundle;";
    let data = java
        .call(is, data, &[])?
        .object()
        .context("nothing of it")?;
    let get = "android/os/BaseBundle.getString(Ljava/lang/String;)Ljava/lang/String;";
    let token = java.call(data, get, &[java.text(key!("BUNDLE_KEY_ID_TOKEN"))?.into()])?;
    Ok(java.read_value(token).filter(|token| !token.is_empty()))
}
fn refused(
    java: Java<'_>,
    error: Option<Object<'_>>,
    which: u64,
    client: &str,
    is_button: bool,
) -> Result<()> {
    let kind = "34 android/credentials/GetCredentialException.getType()Ljava/lang/String;";
    let kind = match error {
        Some(error) => java.read_value(java.call(error, kind, &[])?),
        None => None,
    };
    let kind = kind.unwrap_or_default();
    match kind.rsplit('.').next() {
        Some("TYPE_USER_CANCELED") => say(which, Answer::Cancelled),
        // Once more with the sheet of the button.
        Some("TYPE_NO_CREDENTIAL") if !is_button => begin(which, client.to_owned(), true),
        why => {
            eprintln!("Android's own sign-in: {}", why.unwrap_or("no"));
            say(which, Answer::InBrowser);
        }
    }
    Ok(())
}
