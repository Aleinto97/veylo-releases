# Veylo Privacy Policy

Last updated: 2026-12-27 (applies to Veylo 0.26.0 and later)

Veylo is a local-first media app for Android, Android TV, Windows, macOS and Linux. You can use it
without an account, and nothing is sent to the Veylo maintainer unless you turn on diagnostics or
sign in to sync.

## 1. Who is responsible

The controller for the data described in sections 3 and 4 (your optional account, synced data and
opt-in diagnostics) is **the Veylo maintainer**, reachable through GitHub issues at
https://github.com/Aleinto97/veylo-releases/issues (for anything you'd rather not post publicly,
open an issue asking for a private contact and you will get one). Veylo has no representative in
the EU/UK and no data protection officer.

The services in section 5 are contacted directly by your device. Each of them is responsible for
what it does with your request under its own privacy policy; the Veylo maintainer receives none of
it.

## 2. Data that stays on your device

Your library, watch progress and history, likes, search history, settings, Picks taste profile,
downloads (with the links of unfinished ones) and installed add-on links are stored only in Veylo's
app data folder (on Unix with owner-only permissions; user-only ACLs on Windows). So are a few small
frames of what you watch, at most seventeen a title and forty titles, for Continue watching and for
when you come back to a film; they are never synced, and turning **Settings → Scenes to come back
to** off deletes them. Picks recommendations and the search by vibe are computed on your device by a small model inside
the app; your history, taste and words are never sent anywhere for them. Add-on links and credentials are masked in the
interface and removed from logs and diagnostics.

On Android none of it goes into a cloud backup, or over to a new phone when you copy the old one:
sign in there, or export your library, to take it along.

**Retention:** until you delete them (Settings, or by removing Veylo's data folder; uninstalling
the Android app removes it).

## 3. Optional account and encrypted sync

If you sign in (email and password, Google Sign-In, or by scanning a QR code from a signed-in
device), Veylo uses **Google Firebase Authentication and Cloud Firestore** (Google LLC / Google
Ireland Ltd.):

- **Account data** Firebase holds in readable form: your email address, a user id, sign-in
  timestamps, and the provider you used (with Google Sign-In, the Google account's id, name and
  email that Google shares). Your device talks to `identitytoolkit.googleapis.com`,
  `securetoken.googleapis.com` and `firestore.googleapis.com`. **Google Sign-In** uses Android's own
  account sheet (Credential Manager, Android 14 and later) or, like signing in by QR code, Veylo's
  sign-in page on Firebase Hosting (`<project>.firebaseapp.com`) in your browser, which loads
  Google's sign-in script from `accounts.google.com`. Veylo has no camera permission: you scan the
  QR code with your phone's own camera app.
- **Synced data** (history, progress, saved titles, likes, preferences, add-on links) is encrypted
  on your device with AES-256-GCM under a random 256-bit sync key before upload. The key never
  leaves your devices unencrypted (QR linking hands it over encrypted with a one-time key in the
  QR code; the temporary link document is deleted once picked up), so neither Google nor the
  Veylo maintainer can read your synced library.
- **Legal basis:** performance of the service you asked for (Art. 6(1)(b) GDPR).
- **Transfers:** Google may process this data in the United States and elsewhere, under the EU-US
  Data Privacy Framework and Google's Standard Contractual Clauses.
- **Devices you no longer have:** **Settings → Account → Sign out everywhere else** ends the account's
  sign-ins on all other devices and seals everything again with a new key. When that was asked for is
  kept with the account; what those devices had already stays on them.
- **Retention:** until you delete your account under **Settings → Account → Delete account**, which
  deletes the account and every synced document. You can export your history to JSON first.

## 4. Optional diagnostics (off by default)

Diagnostics are **off** until you turn on **Opt-in diagnostics** in Settings. While they are on,
Veylo writes short reports to the same **Google Firebase** project as the optional account (Cloud
Firestore; Google LLC / Google Ireland Ltd.):

- a **crash report** the next time Veylo starts after a crash: the error message and stack trace. If
  a crash was already recorded on the device when you turned diagnostics on, that one is sent too;
- a **performance report** when finding something to play took 8 seconds or more: how long it took,
  how many sources there were, film or series, and whether one was chosen, never the title;
- a **playback report** when a film, episode or trailer would not play: that it failed and one fixed
  word for why (such as "network"), never the title, the source or its address.

Each report carries the app version, the operating system (or "Android TV"), the CPU architecture,
the HDR formats of the screen and the time, and at most 15 are sent per session. Web addresses,
add-on links, API keys, tokens, email addresses and home-folder paths are removed first. No device
name, computer name or serial number is sent. Google sees the IP address your device connects from,
as any server does.

If you are signed in, the reports are stored **under your account** (your user id is part of where
they are kept). If you are not, Veylo makes a temporary anonymous Firebase account to send the
report and deletes that account straight away. The Veylo maintainer can read the reports.

- **Legal basis:** your consent (Art. 6(1)(a) GDPR), which you withdraw by turning the setting off;
  nothing more is sent from then on.
- **Transfers:** as in section 3.
- **Retention:** reports sent while signed in are deleted with your account (**Settings → Account →
  Delete account**). Reports sent while signed out carry no identifier and are kept until the
  maintainer deletes them.

"Copy report" in Settings only puts a redacted report on your clipboard; it sends nothing.

## 5. Services your device contacts directly

To show and play what you browse, Veylo's own code connects from your device to the services
below. They receive your IP address, the request (usually a film or series id, a title name or an
image address) and a generic app user agent (YouTube gets the user agent of one of its own
players); never your account, history or settings.

- **Catalog and metadata add-ons:** Cinemeta (`v3-cinemeta.strem.io`) and Kitsu
  (`anime-kitsu.strem.fun`), installed by default; ElfHosted's TMDB add-on (`tmdb.elfhosted.com`);
  any add-on you install yourself.
- **Artwork and details:** BetterPosters (`btttr.cc`, unless you turn it off in Settings), TMDB's
  image server (`image.tmdb.org`), Metahub (`images.metahub.space`), TheTVDB artwork
  (`artworks.thetvdb.com`), TVmaze (`api.tvmaze.com`, `static.tvmaze.com`), Wikidata and Wikimedia
  Commons (`www.wikidata.org`, `query.wikidata.org`, `commons.wikimedia.org`,
  `upload.wikimedia.org`, `thumb.wikimedia.org`), Wikipedia (`en.wikipedia.org`, and `it.wikipedia.org` when the app speaks
  Italian), AniList (`graphql.anilist.co`, images
  from `s4.anilist.co`), and the anime id maps `arm.haglund.dev` and `api.ani.zip`. Add-ons and
  these services can name pictures on other servers, which are then loaded from there.
- **Search:** what you type is answered first by an index inside the app, on your device, and then
  sent to the catalogs you have (Cinemeta, Kitsu and add-ons with search). When the index has
  nothing called what you typed, ElfHosted's TMDB add-on is asked for it too. Opening a person's
  page asks Wikidata and Wikipedia about that person.
- **During playback:** the stream addresses your add-ons return; subtitles from the OpenSubtitles
  add-on (`opensubtitles-v3.strem.io`), when you open their list, when the film lacks those your
  settings ask for, and when you step back in a film that has none (**Settings → Playback**,
  "Subtitles when you step back"). It and your add-ons with subtitles are told the name of the file
  you play and, where known, its size and a fingerprint, so that the subtitles fit it;
  intro/credits markers from IntroDB (`api.introdb.app`),
  AniSkip (`api.aniskip.com`) and Kitsu (`kitsu.app`).
- **YouTube:** title pages show trailer thumbnails from `i.ytimg.com`. When you choose to watch a
  trailer or clip it plays inside Veylo: Veylo asks `www.youtube.com` for the video and streams it
  from YouTube's video servers (`googlevideo.com`). If it will not play you can open it on YouTube in
  your browser instead. Google's privacy policy applies to these requests.
- **Stream add-ons:** Veylo ships none. The ones you install are asked for streams only when you
  press Play or Download, open a title's Sources, or go on to the next episode (or, if you enable it
  in Settings, while browsing), and again when a download's link has expired. While **Up Next
  countdown** is on they are asked for the next episode some minutes before the end of this one, so
  that it can begin at once. An add-on that also offers catalogs, details, search or subtitles is
  asked for those as you browse and play. Their own policies apply.
- **Stremio import:** if you choose to import your add-ons from a Stremio account, the email and
  password you type are sent once to Stremio's API (`api.strem.io`) to fetch your add-on list, then
  Veylo logs that session out. Nothing is stored.
- **Update checks:** at launch and every few hours while it is open, Veylo asks GitHub's API
  (`api.github.com`) for the latest release, and downloads updates only from GitHub (`github.com`
  and its release servers), refusing any file whose SHA-256 checksum doesn't match.

**Legal basis:** these requests are what you ask the app to do, made by your device; the Veylo
maintainer does not receive or store them.

## 6. Your rights

Under the GDPR and similar laws (UK GDPR, CCPA/CPRA) you have the right to access, correct, export
and delete your data, to restrict or object to processing, and to withdraw consent at any time
without affecting earlier processing. In the app: export your library and add-on bundle in
Settings, delete local data by removing the data folder, delete your account and synced data
under **Settings → Account → Delete account**, and turn diagnostics off. For anything else, contact
the maintainer (section 1). You also have the right to lodge a complaint with a data protection
supervisory authority, in particular in the EU/EEA country where you live or work.

Veylo does not sell or share personal data for advertising, and makes no automated decisions with
legal effects about you.

## 7. Children

Veylo is not directed at children under 13, or under 16 where local law sets that age for consent
to online services. Accounts and diagnostics are not meant for them; if you believe a child has
created an account, ask for its deletion (section 1).

## 8. Changes

When this policy changes, the new version ships with the next release (in the app under licences)
and in the repository, with the date above updated. Material changes, such as a new service that
receives data, are named in the release notes.
