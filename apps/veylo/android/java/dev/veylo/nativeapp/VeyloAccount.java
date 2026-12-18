package dev.veylo.nativeapp;

import android.app.Activity;
import android.app.PictureInPictureParams;
import android.content.Context;
import android.content.pm.PackageManager;
import android.credentials.Credential;
import android.credentials.CredentialManager;
import android.credentials.CredentialOption;
import android.credentials.GetCredentialException;
import android.credentials.GetCredentialRequest;
import android.credentials.GetCredentialResponse;
import android.os.Build;
import android.os.Bundle;
import android.os.CancellationSignal;
import android.os.OutcomeReceiver;
import android.util.Rational;
import android.view.View;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import java.util.concurrent.atomic.AtomicLong;
import java.util.concurrent.atomic.AtomicReference;

/**
 * Native Google Sign-In sheet for apps/veylo on Android 14+ (API 34+) using the platform
 * CredentialManager directly (no third-party Play Services / AndroidX jars required).
 * Publishes one result for Rust to poll via take():
 *   "token:<google_id_token>" | "cancel:" | "fallback:<reason>" | "error:<reason>"
 */
public final class VeyloAccount {
    private static final String TYPE_GOOGLE_ID_TOKEN =
            "com.google.android.libraries.identity.googleid.TYPE_GOOGLE_ID_TOKEN_CREDENTIAL";
    private static final String TYPE_GOOGLE_ID_TOKEN_SIWG =
            "com.google.android.libraries.identity.googleid.TYPE_GOOGLE_ID_TOKEN_SIWG_CREDENTIAL";
    private static final String KEY_SUBTYPE =
            "com.google.android.libraries.identity.googleid.BUNDLE_KEY_GOOGLE_ID_TOKEN_SUBTYPE";
    private static final String KEY_ID_TOKEN =
            "com.google.android.libraries.identity.googleid.BUNDLE_KEY_ID_TOKEN";

    private static final String KEY_SERVER_CLIENT_ID =
            "com.google.android.libraries.identity.googleid.BUNDLE_KEY_SERVER_CLIENT_ID";
    private static final String KEY_FILTER_AUTHORIZED =
            "com.google.android.libraries.identity.googleid.BUNDLE_KEY_FILTER_BY_AUTHORIZED_ACCOUNTS";
    private static final String KEY_REQUEST_PHONE =
            "com.google.android.libraries.identity.googleid.BUNDLE_KEY_REQUEST_VERIFIED_PHONE_NUMBER";
    private static final String KEY_AUTO_SELECT =
            "com.google.android.libraries.identity.googleid.BUNDLE_KEY_AUTO_SELECT_ENABLED";

    private static final String SIWG_KEY_SERVER_CLIENT_ID =
            "com.google.android.libraries.identity.googleid.siwg.BUNDLE_KEY_SERVER_CLIENT_ID";
    private static final String SIWG_KEY_AUTO_SELECT =
            "com.google.android.libraries.identity.googleid.siwg.BUNDLE_KEY_AUTO_SELECT_ENABLED";

    private static final AtomicReference<String> RESULT = new AtomicReference<>(null);
    private static final AtomicLong OP_SEQ = new AtomicLong(0);

    private VeyloAccount() {}

    public static String take() {
        return RESULT.getAndSet(null);
    }

    private static void publish(long seq, String value) {
        if (OP_SEQ.get() == seq) {
            RESULT.set(value);
        }
    }

    public static void signInWithGoogle(final Activity activity, final String webClientId) {
        final long seq = OP_SEQ.incrementAndGet();
        RESULT.set(null);
        if (Build.VERSION.SDK_INT < 34) {
            publish(seq, "fallback:Android version requires browser sign-in");
            return;
        }
        if (activity == null || webClientId == null || webClientId.trim().isEmpty()) {
            publish(seq, "error:Google sign-in is not configured");
            return;
        }
        activity.runOnUiThread(() -> startCredentialFlow(activity, webClientId.trim(), seq, false));
    }

    private static Bundle googleIdBundle(String webClientId, boolean siwg) {
        Bundle b = new Bundle();
        if (siwg) {
            b.putString(SIWG_KEY_SERVER_CLIENT_ID, webClientId);
            b.putBoolean(SIWG_KEY_AUTO_SELECT, true);
            b.putString(KEY_SUBTYPE, TYPE_GOOGLE_ID_TOKEN_SIWG);
        } else {
            b.putString(KEY_SERVER_CLIENT_ID, webClientId);
            b.putBoolean(KEY_FILTER_AUTHORIZED, false);
            b.putBoolean(KEY_REQUEST_PHONE, false);
            b.putBoolean(KEY_AUTO_SELECT, false);
        }
        return b;
    }

    private static void startCredentialFlow(
            final Activity activity,
            final String webClientId,
            final long seq,
            final boolean siwg) {
        try {
            CredentialManager cm =
                    (CredentialManager) activity.getSystemService(Context.CREDENTIAL_SERVICE);
            if (cm == null) {
                publish(seq, "fallback:Credential Manager unavailable");
                return;
            }
            Bundle reqData = googleIdBundle(webClientId, siwg);
            Bundle candData = googleIdBundle(webClientId, siwg);
            CredentialOption option = new CredentialOption.Builder(
                            TYPE_GOOGLE_ID_TOKEN, reqData, candData)
                    .setIsSystemProviderRequired(true)
                    .build();
            GetCredentialRequest request = new GetCredentialRequest.Builder(new Bundle())
                    .addCredentialOption(option)
                    .build();
            cm.getCredential(
                    activity,
                    request,
                    new CancellationSignal(),
                    activity.getMainExecutor(),
                    new OutcomeReceiver<GetCredentialResponse, GetCredentialException>() {
                        @Override
                        public void onResult(GetCredentialResponse response) {
                            try {
                                Credential cred = response != null ? response.getCredential() : null;
                                if (cred != null && TYPE_GOOGLE_ID_TOKEN.equals(cred.getType())) {
                                    String token = cred.getData().getString(KEY_ID_TOKEN);
                                    if (token != null && !token.isEmpty()) {
                                        publish(seq, "token:" + token);
                                        return;
                                    }
                                }
                                publish(seq, "error:Google did not return an account");
                            } catch (Throwable t) {
                                publish(seq, "error:" + describe(t));
                            }
                        }

                        @Override
                        public void onError(GetCredentialException e) {
                            String type = e != null ? e.getType() : "";
                            if (GetCredentialException.TYPE_USER_CANCELED.equals(type)) {
                                publish(seq, "cancel:");
                            } else if (!siwg && GetCredentialException.TYPE_NO_CREDENTIAL.equals(type)) {
                                // Retry once with the explicit Sign-In-With-Google sheet.
                                startCredentialFlow(activity, webClientId, seq, true);
                            } else if (GetCredentialException.TYPE_NO_CREDENTIAL.equals(type)) {
                                publish(seq, "fallback:No Google account found in Credential Manager");
                            } else {
                                publish(seq, "fallback:" + describe(e));
                            }
                        }
                    });
        } catch (Throwable t) {
            publish(seq, "fallback:" + describe(t));
        }
    }

    @SuppressWarnings("deprecation")
    public static void setImmersive(final Activity activity, final boolean on) {
        if (activity == null) return;
        activity.runOnUiThread(() -> {
            try {
                Window window = activity.getWindow();
                if (window == null) return;
                if (on) {
                    window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
                } else {
                    window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
                }
                if (Build.VERSION.SDK_INT >= 28 && Build.VERSION.SDK_INT < 35) {
                    WindowManager.LayoutParams lp = window.getAttributes();
                    lp.layoutInDisplayCutoutMode = on
                            ? WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
                            : WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_DEFAULT;
                    window.setAttributes(lp);
                }
                View decor = window.getDecorView();
                if (Build.VERSION.SDK_INT >= 30) {
                    WindowInsetsController controller = window.getInsetsController();
                    if (controller != null) {
                        if (on) {
                            controller.setSystemBarsBehavior(
                                    WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
                            controller.hide(WindowInsets.Type.systemBars());
                        } else {
                            controller.show(WindowInsets.Type.systemBars());
                        }
                    }
                } else if (decor != null) {
                    int flags = on
                            ? (View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                                    | View.SYSTEM_UI_FLAG_FULLSCREEN
                                    | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                                    | View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                                    | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                                    | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION)
                            : View.SYSTEM_UI_FLAG_VISIBLE;
                    decor.setSystemUiVisibility(flags);
                }
                if (decor != null) {
                    decor.requestApplyInsets();
                }
            } catch (Throwable ignored) {
                // Keep playback running if a ROM rejects an insets/window call.
            }
        });
    }

    public static boolean isPipSupported(final Activity activity) {
        if (activity == null || Build.VERSION.SDK_INT < 26) return false;
        try {
            PackageManager pm = activity.getPackageManager();
            return pm != null && pm.hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE);
        } catch (Throwable ignored) {
            return false;
        }
    }

    public static boolean isInPip(final Activity activity) {
        if (activity == null || Build.VERSION.SDK_INT < 26) return false;
        try {
            return activity.isInPictureInPictureMode();
        } catch (Throwable ignored) {
            return false;
        }
    }

    private static PictureInPictureParams buildPipParams(int num, int den, boolean autoEnter) {
        double ratio = (num > 0 && den > 0) ? ((double) num / (double) den) : (16.0 / 9.0);
        if (ratio < 0.42) ratio = 0.42;
        if (ratio > 2.38) ratio = 2.38;
        int scaledNum = (int) Math.round(ratio * 1000.0);
        PictureInPictureParams.Builder builder =
                new PictureInPictureParams.Builder().setAspectRatio(new Rational(scaledNum, 1000));
        if (Build.VERSION.SDK_INT >= 31) {
            builder.setAutoEnterEnabled(autoEnter);
            builder.setSeamlessResizeEnabled(false);
        }
        return builder.build();
    }

    public static boolean enterPip(final Activity activity, final int num, final int den) {
        if (!isPipSupported(activity)) return false;
        activity.runOnUiThread(() -> {
            try {
                activity.enterPictureInPictureMode(buildPipParams(num, den, false));
            } catch (Throwable ignored) {
                // ROM rejected PiP; playback stays in the window.
            }
        });
        return true;
    }

    public static void updatePip(final Activity activity, final boolean playing, final int num, final int den) {
        if (!isPipSupported(activity) || Build.VERSION.SDK_INT < 31) return;
        activity.runOnUiThread(() -> {
            try {
                activity.setPictureInPictureParams(buildPipParams(num, den, playing));
            } catch (Throwable ignored) {
                // Ignore if activity is finishing or ROM rejects PiP params.
            }
        });
    }

    private static String describe(Throwable t) {
        if (t == null) return "unknown error";
        String m = t.getMessage();
        return (m != null && !m.trim().isEmpty()) ? m.trim() : t.getClass().getSimpleName();
    }
}
