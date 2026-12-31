# Veylo accounts (Firebase)

Sign-in and sync between a person's devices (`src/backend/account.rs`, Settings → Account) use a
Firebase project: Authentication (email/password, Google, anonymous for a computer waiting on its
QR code) and Firestore (`firestore.rules` here). Before the rules are published, `tools/do.sh rules`
asks the service itself what they allow, without publishing anything:

```sh
set -a && source ~/.config/veylo/firebase.env && set +a
../../../tools/do.sh rules && firebase deploy --only firestore:rules --project "${VEYLO_FIREBASE_PROJECT}"
```

They go by what the released versions write: installed copies keep syncing until they are updated.

A build gets the project from these environment variables at compile time. Release builds take
them from the repository's Actions secrets; never commit them:

| Variable | Where it comes from |
|---|---|
| `VEYLO_FIREBASE_API_KEY` | Project settings → General → Web API Key |
| `VEYLO_FIREBASE_PROJECT` | Project settings → General → Project ID |
| `VEYLO_GOOGLE_WEB_CLIENT` | Authentication → Sign-in method → Google → Web SDK configuration → Web client ID |

Browser and QR sign-in go through `hosting/sign-in.html`, published with Firebase Hosting
at `https://<project>.firebaseapp.com/sign-in.html`. Before deploying, fill in
`__WEB_CLIENT_ID__`, `__FIREBASE_API_KEY__`, and `__FIREBASE_PROJECT__` into a temporary
`public/sign-in.html` (never commit the filled file):

```sh
set -a && source ~/.config/veylo/firebase.env && set +a
mkdir -p public
sed \
  -e "s|__WEB_CLIENT_ID__|${VEYLO_GOOGLE_WEB_CLIENT}|g" \
  -e "s|__FIREBASE_API_KEY__|${VEYLO_FIREBASE_API_KEY}|g" \
  -e "s|__FIREBASE_PROJECT__|${VEYLO_FIREBASE_PROJECT}|g" \
  hosting/sign-in.html > public/sign-in.html
firebase deploy --only hosting --project "${VEYLO_FIREBASE_PROJECT}"
rm -rf public
```

Without them the app has no Account section. Android's Google sign-in also needs the release
key's SHA-1 and SHA-256 registered on the project's Android app (`dev.veylo.dx`).
