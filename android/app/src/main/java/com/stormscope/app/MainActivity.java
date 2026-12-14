package com.stormscope.app;

import android.Manifest;
import android.annotation.SuppressLint;
import android.content.Context;
import android.content.Intent;
import android.graphics.Color;
import android.net.Uri;
import java.io.File;
import android.content.SharedPreferences;
import android.content.pm.ActivityInfo;
import android.content.pm.PackageManager;
import android.location.Location;
import android.location.LocationListener;
import android.location.LocationManager;
import android.media.AudioAttributes;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.PowerManager;
import android.os.SystemClock;
import android.provider.Settings;
import android.speech.tts.TextToSpeech;
import android.util.Log;
import android.view.View;
import android.view.ViewGroup;
import android.webkit.CookieManager;
import android.webkit.JavascriptInterface;
import android.webkit.WebChromeClient;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;
import android.widget.Toast;

import java.util.ArrayDeque;
import java.util.Locale;

import androidx.core.content.FileProvider;
import androidx.core.view.WindowInsetsCompat;

import com.google.androidgamesdk.GameActivity;

/**
 * GameActivity owns the window, surface, lifecycle and IME plumbing.
 *
 * The Rust glue (libstormscope_android.so, from crates/stormscope-android)
 * registers itself here and runs android_main on its own thread.
 *
 * We also keep the latest GPS/network fix in a static field. The Rust side
 * polls {@link #stormscopeLocation()} once the first frame is up, centres the
 * map on it, selects the nearest radar and points the forecast at it.
 */
public class MainActivity extends GameActivity {
    static {
        System.loadLibrary("stormscope_android");
    }

    private static final int LOCATION_REQUEST = 0x4750; // "GP"
    private static final int NOTIFICATION_REQUEST = 0x4751; // "GP" + 1
    private static final int AUDIO_REQUEST = 0x4752; // "GP" + 2
    /** Intent extra: the Storm Watch notification was tapped. */
    public static final String EXTRA_AI_BRIEF = "stormscope_ai_brief";
    /** Intent extra: the tapped alert notification's NWS id. */
    public static final String EXTRA_ALERT_ID = "stormscope_alert_id";

    /** One-shot flag parked by the notification, consumed by Rust's UI loop. */
    private static volatile boolean sPendingAiBrief;
    private static volatile String sPendingAlertId;
    /** Set when the app returns to the foreground after being paused. */
    private static volatile boolean sPendingResumeRefresh;
    /** How long the last pause lasted, in ms (read once by Rust on resume). */
    private static volatile long sPendingBackgroundMs;
    /** Elapsed-realtime clock when the activity was paused. */
    private static volatile long sPausedAtElapsed;
    private static boolean sHasResumed;

    /** Latest fix as {lat, lon}; volatile because Rust reads it on its own thread. */
    private static volatile double[] sLocation;

    private static LocationManager sManager;
    private static LocationListener sListener;
    private static boolean sPermissionAsked;
    private static SharedPreferences sPrefs;
    private static Context sContext;
    private static volatile boolean sForeground;

    /**
     * Refresh the watcher's foreground flag while the UI is open. The service
     * runs in :watch, so it cannot see {@link #sForeground}; a heartbeat lets
     * it distinguish "app open" from "UI process died without calling onPause".
     */
    private static final long STORM_WATCH_HEARTBEAT_MS = 60_000L;
    private static final long STORM_WATCH_LOCATION_WRITE_MS = 30_000L;
    private static long sLastStormWatchLocationWrite;
    private static final Handler sStormWatchHeartbeat = new Handler(Looper.getMainLooper());
    private static final Runnable sStormWatchHeartbeatTick = new Runnable() {
        @Override
        public void run() {
            if (sForeground) {
                writeStormWatchState();
                sStormWatchHeartbeat.postDelayed(this, STORM_WATCH_HEARTBEAT_MS);
            }
        }
    };

    /** Soft-keyboard height in px, straight from GameActivity's IME insets. */
    private static volatile int sImeInset;

    /** In-app YouTube player overlay (null when closed). */
    private static volatile WebView sVideoView;

    private static final String TAG = "stormscope";
    private static final int TTS_PENDING_MAX = 8;
    /** Android's system TTS engine; announcements are queued until it is ready. */
    private static volatile TextToSpeech sTts;
    private static volatile boolean sTtsReady;
    private static final ArrayDeque<String> sTtsPending = new ArrayDeque<>();

    /** RECORD_AUDIO is being requested for the Gemini Live session. */
    private static volatile boolean sLivePermissionPending;
    /** A live session is waiting for the permission dialog to close. */
    private static volatile boolean sLivePendingStart;
    /** One-shot audio error for the Rust session thread. */
    private static volatile String sLiveError;
    /** One-shot audio error for the dedicated alert playback lane. */
    private static volatile String sAlertError;

    /**
     * Tells the Rust data thread whether the activity is visible. While this
     * is false the live radar poller is stopped, so a backgrounded app does
     * not keep downloading scans (or growing the timeline).
     */
    private static native void nativeSetForeground(boolean foreground);

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        sContext = getApplicationContext();
        Intent launch = getIntent();
        sPendingAiBrief = launch != null && launch.getBooleanExtra(EXTRA_AI_BRIEF, false);
        sPendingAlertId = launch == null ? null : launch.getStringExtra(EXTRA_ALERT_ID);
        if (launch != null) {
            // Consume the tap extras so an activity recreation cannot reopen
            // the forecast or an old alert.
            launch.removeExtra(EXTRA_AI_BRIEF);
            launch.removeExtra(EXTRA_ALERT_ID);
            setIntent(launch);
        }
        sPrefs = getSharedPreferences("stormscope", MODE_PRIVATE);
        if (StormWatchState.takeDisabled(this)) {
            // The user stopped the watcher from its notification, possibly
            // while this process was not running.
            sPrefs.edit().putBoolean("storm_watch_enabled", false).apply();
        }
        seedStormWatchState();
        startLocation(false);
        initTts();
        if (sPrefs.getBoolean("storm_watch_enabled", false)) {
            if (StormWatchService.notificationsEnabled(this)) {
                try {
                    StormWatchService.start(this);
                } catch (Exception e) {
                    Log.w(TAG, "Storm Watch could not start: " + e);
                }
            } else {
                // Never let the watcher run invisibly: with notifications off
                // its only UI is gone and every alert would be dropped.
                sPrefs.edit().putBoolean("storm_watch_enabled", false).apply();
                Toast.makeText(this,
                        "Storm Watch is off because notifications are disabled",
                        Toast.LENGTH_LONG).show();
            }
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        sForeground = true;
        nativeSetForeground(true);
        writeStormWatchState();
        sStormWatchHeartbeat.removeCallbacks(sStormWatchHeartbeatTick);
        sStormWatchHeartbeat.postDelayed(sStormWatchHeartbeatTick, STORM_WATCH_HEARTBEAT_MS);
        // The first onResume is the launch itself. Later ones mean the app was
        // paused in the background; Rust uses this to catch the live radar up.
        if (sHasResumed) {
            sPendingResumeRefresh = true;
            long paused = sPausedAtElapsed;
            sPendingBackgroundMs = paused == 0
                ? 0
                : Math.max(0, SystemClock.elapsedRealtime() - paused);
        }
        sHasResumed = true;
        GeminiLiveAudio.resumeCapture();
        WebView video = sVideoView;
        if (video != null) {
            video.onResume();
        }
    }

    @Override
    protected void onPause() {
        sForeground = false;
        sPausedAtElapsed = SystemClock.elapsedRealtime();
        sStormWatchHeartbeat.removeCallbacks(sStormWatchHeartbeatTick);
        writeStormWatchState();
        nativeSetForeground(false);
        // Free the microphone as soon as the app leaves the foreground; the
        // Gemini Live WebSocket can stay connected for a short background
        // spell, and onResume restarts capture.
        GeminiLiveAudio.pauseCapture();
        WebView video = sVideoView;
        if (video != null) {
            video.onPause();
        }
        super.onPause();
    }

    /** singleTask: notification taps arrive here when the app is alive. */
    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        if (intent != null) {
            if (intent.getBooleanExtra(EXTRA_AI_BRIEF, false)) {
                sPendingAiBrief = true;
            }
            sPendingAlertId = intent.getStringExtra(EXTRA_ALERT_ID);
            intent.removeExtra(EXTRA_AI_BRIEF);
            intent.removeExtra(EXTRA_ALERT_ID);
        } else {
            sPendingAlertId = null;
        }
        setIntent(intent);
    }

    /**
     * Called from Rust (JNI, UI thread): consume the tapped alert notification's
     * id once, so the app can open that alert's detail.
     */
    public String stormscopeTakeAlertId() {
        String id = sPendingAlertId;
        sPendingAlertId = null;
        return id;
    }

    /**
     * Called from Rust (JNI, UI thread): consume the persistent notification's
     * tap request exactly once and return whether it was pending. Rust opens
     * the forecast page for it.
     */
    public boolean stormscopeTakeAiBriefRequest() {
        boolean pending = sPendingAiBrief;
        sPendingAiBrief = false;
        return pending;
    }

    /**
     * Called from Rust (JNI, UI thread): consume the "returned to foreground"
     * flag exactly once. Rust then refreshes the live radar if it is stale.
     */
    public boolean stormscopeTakeResumeRefresh() {
        boolean pending = sPendingResumeRefresh;
        sPendingResumeRefresh = false;
        return pending;
    }

    /**
     * Called from Rust (JNI, UI thread): how long the activity was paused
     * before this resume, in milliseconds. Consumed once; 0 means unknown.
     */
    public long stormscopeTakeResumeBackgroundMs() {
        long ms = sPendingBackgroundMs;
        sPendingBackgroundMs = 0;
        return ms;
    }

    /** Called from Rust: can this app request package installs? */
    public boolean stormscopeCanInstallPackages() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            return getPackageManager().canRequestPackageInstalls();
        }
        return true;
    }

    /** Called from Rust: open the "install unknown apps" page for Stormscope. */
    public void stormscopeOpenInstallSettings() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            try {
                Intent intent = new Intent(
                        Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                        Uri.parse("package:" + getPackageName()));
                startActivity(intent);
            } catch (Exception e) {
                Log.e(TAG, "stormscopeOpenInstallSettings failed", e);
            }
        }
    }

    /** Called from Rust (JNI, UI thread): one subtle tick per scrub frame. */
    public void stormscopeHapticTick() {
        try {
            getWindow().getDecorView().performHapticFeedback(
                    android.view.HapticFeedbackConstants.CLOCK_TICK);
        } catch (Exception e) {
            Log.d(TAG, "haptic tick failed", e);
        }
    }

    /** Called from Rust (JNI, UI thread): hand an APK to the system installer. */
    public void stormscopeInstallApk(String path) {
        try {
            File file = new File(path);
            Uri uri = FileProvider.getUriForFile(this, getPackageName() + ".fileprovider", file);
            Intent intent = new Intent(Intent.ACTION_VIEW)
                    .setDataAndType(uri, "application/vnd.android.package-archive")
                    .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION
                            | Intent.FLAG_ACTIVITY_NEW_TASK);
            startActivity(intent);
        } catch (Exception e) {
            Log.e(TAG, "stormscopeInstallApk failed", e);
        }
    }

    /**
     * Called from Rust (JNI, UI thread): open a video in the installed YouTube
     * app, falling back to the browser if YouTube is not available. The embed
     * player is unreliable in Android WebViews (sign-in/bot interstitial).
     */
    public void stormscopeOpenYouTube(String videoId) {
        String watchUrl = "https://www.youtube.com/watch?v=" + videoId;
        try {
            Intent app = new Intent(Intent.ACTION_VIEW, Uri.parse("vnd.youtube:" + videoId));
            app.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            startActivity(app);
            return;
        } catch (Exception e) {
            Log.w(TAG, "YouTube app unavailable, opening browser", e);
        }
        try {
            Intent browser = new Intent(Intent.ACTION_VIEW, Uri.parse(watchUrl));
            browser.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            startActivity(browser);
        } catch (Exception e) {
            Log.e(TAG, "stormscopeOpenYouTube failed", e);
        }
    }

    /**
     * In-app WebView player retained as a fallback implementation. YouTube's
     * bot check currently makes it unreliable on Android.
     */
    @SuppressLint("SetJavaScriptEnabled")
    public void stormscopeOpenVideo(String html) {
        runOnUiThread(() -> {
            closeVideo();
            setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE);
            setVideoFullscreen(true);
            WebView web = new WebView(this);
            WebSettings settings = web.getSettings();
            settings.setJavaScriptEnabled(true);
            settings.setDomStorageEnabled(true);
            settings.setMediaPlaybackRequiresUserGesture(false);
            settings.setAllowFileAccess(false);
            settings.setAllowContentAccess(false);
            // WebView's default UA contains `; wv` and the app package, which
            // makes YouTube treat the player as an automation client. Present
            // the same desktop Chrome identity the Linux/Windows player uses.
            settings.setUserAgentString(
                    "Mozilla/5.0 (X11; Linux x86_64) "
                            + "AppleWebKit/537.36 (KHTML, like Gecko) "
                            + "Chrome/140.0.0.0 Safari/537.36");
            CookieManager cookies = CookieManager.getInstance();
            cookies.setAcceptCookie(true);
            cookies.setAcceptThirdPartyCookies(web, true);
            cookies.setCookie("https://www.youtube.com", "CONSENT=YES+cb");
            cookies.setCookie("https://www.youtube-nocookie.com", "CONSENT=YES+cb");
            cookies.flush();
            web.setBackgroundColor(Color.BLACK);
            web.setKeepScreenOn(true);
            web.addJavascriptInterface(new VideoBridge(), "StormscopeVideo");
            web.setWebViewClient(new WebViewClient());
            web.setWebChromeClient(new WebChromeClient());
            FrameLayout.LayoutParams params = new FrameLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT,
                    ViewGroup.LayoutParams.MATCH_PARENT);
            addContentView(web, params);
            sVideoView = web;
            // A real HTTPS base URL gives the YouTube iframe the Referer it
            // requires (missing Referer shows YouTube error 153).
            web.loadDataWithBaseURL(
                    "https://github.com/photon01666/stormscope/",
                    html,
                    "text/html",
                    "utf-8",
                    null);
        });
    }

    private void closeVideo() {
        WebView web = sVideoView;
        sVideoView = null;
        setVideoFullscreen(false);
        setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_FULL_SENSOR);
        if (web != null) {
            try {
                web.stopLoading();
                web.loadUrl("about:blank");
                ViewGroup parent = (ViewGroup) web.getParent();
                if (parent != null) {
                    parent.removeView(web);
                }
                web.destroy();
            } catch (Exception e) {
                Log.w(TAG, "closing video WebView failed", e);
            }
        }
    }

    private void setVideoFullscreen(boolean fullscreen) {
        View decor = getWindow().getDecorView();
        if (fullscreen) {
            decor.setSystemUiVisibility(View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                    | View.SYSTEM_UI_FLAG_FULLSCREEN
                    | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                    | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                    | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
                    | View.SYSTEM_UI_FLAG_LAYOUT_STABLE);
        } else {
            decor.setSystemUiVisibility(View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                    | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                    | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION);
        }
    }

    private final class VideoBridge {
        @JavascriptInterface
        public void command(String command) {
            runOnUiThread(() -> {
                if ("close".equals(command)) {
                    closeVideo();
                }
            });
        }
    }

    @Override
    public void onBackPressed() {
        if (sVideoView != null) {
            closeVideo();
            return;
        }
        super.onBackPressed();
    }

    @Override
    protected void onDestroy() {
        // GameActivity.onDestroy() calls terminateNativeCode(), which waits for
        // the Rust ALooper thread to return from android_main. winit 0.30's
        // Android backend ignores MainEvent::Destroy, so that thread never
        // exits and the UI thread deadlocks -- the pending Storm Watch service
        // start then ANRs after 20 seconds. Storm Watch lives in its own
        // :watch process, so there is nothing in this process worth keeping
        // alive: stop the UI-only resources and end the process for a clean
        // relaunch instead of calling super.onDestroy().
        sForeground = false;
        sStormWatchHeartbeat.removeCallbacks(sStormWatchHeartbeatTick);
        writeStormWatchState();
        closeVideo();
        sLivePendingStart = false;
        sLivePermissionPending = false;
        GeminiLiveAudio.stop();
        GeminiLiveAudio.stopAlertPlayback();
        TextToSpeech tts = sTts;
        sTts = null;
        sTtsReady = false;
        if (tts != null) {
            try {
                tts.stop();
                tts.shutdown();
            } catch (Exception ignored) {
            }
        }
        Log.i(TAG, "MainActivity destroyed; exiting process for a clean relaunch");
        android.os.Process.killProcess(android.os.Process.myPid());
    }

    @Override
    public WindowInsetsCompat onApplyWindowInsets(View view, WindowInsetsCompat insets) {
        sImeInset = insets.getInsets(WindowInsetsCompat.Type.ime()).bottom;
        return super.onApplyWindowInsets(view, insets);
    }

    /** Called from Rust (JNI, UI thread): soft-keyboard height in px. */
    public int stormscopeImeInset() {
        return sImeInset;
    }

    /** Set up the system TTS engine once; Rust queues announcements until ready. */
    private void initTts() {
        if (sTts != null) {
            return;
        }
        sTtsReady = false;
        try {
            sTts = new TextToSpeech(this, status -> {
                if (status != TextToSpeech.SUCCESS) {
                    Log.w(TAG, "text-to-speech init failed: " + status);
                    return;
                }
                TextToSpeech tts = sTts;
                if (tts == null) {
                    return;
                }
                int language = tts.setLanguage(Locale.US);
                if (language == TextToSpeech.LANG_MISSING_DATA
                        || language == TextToSpeech.LANG_NOT_SUPPORTED) {
                    Log.w(TAG, "US English TTS voice unavailable; using engine default");
                }
                tts.setSpeechRate(1.0f);
                tts.setPitch(1.0f);
                tts.setAudioAttributes(new AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_ALARM)
                        .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                        .build());
                synchronized (sTtsPending) {
                    sTtsReady = true;
                    while (!sTtsPending.isEmpty()) {
                        speakNow(sTtsPending.removeFirst());
                    }
                }
                Log.i(TAG, "text-to-speech ready");
            });
        } catch (Exception e) {
            sTts = null;
            Log.w(TAG, "text-to-speech unavailable: " + e);
        }
    }

    /**
     * Called from Rust (JNI, Java main thread): queue an announcement. Text
     * arriving before the engine finishes initializing is held in a short
     * bounded queue and flushed on init.
     */
    public void stormscopeSpeak(String text) {
        if (text == null || text.trim().isEmpty()) {
            return;
        }
        synchronized (sTtsPending) {
            if (!sTtsReady || sTts == null) {
                if (sTtsPending.size() >= TTS_PENDING_MAX) {
                    sTtsPending.removeFirst();
                }
                sTtsPending.addLast(text);
                return;
            }
            speakNow(text);
        }
    }

    private static void speakNow(String text) {
        TextToSpeech tts = sTts;
        if (tts == null) {
            return;
        }
        int result = tts.speak(
                text,
                TextToSpeech.QUEUE_ADD,
                null,
                "stormscope-" + System.nanoTime());
        if (result != TextToSpeech.SUCCESS) {
            Log.w(TAG, "text-to-speech speak failed: " + result);
        }
    }

    /**
     * Called from Rust (JNI, Java main thread): initialize the Gemini Live
     * microphone/speaker, asking for RECORD_AUDIO the first time. The Rust
     * session thread polls {@link #stormscopeLiveAudioState()} until ready.
     */
    public void stormscopeLiveAudioStart() {
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO)
                != PackageManager.PERMISSION_GRANTED) {
            sLivePendingStart = true;
            sLivePermissionPending = true;
            requestPermissions(
                    new String[]{Manifest.permission.RECORD_AUDIO},
                    AUDIO_REQUEST);
            return;
        }
        GeminiLiveAudio.start();
        if (!GeminiLiveAudio.isRunning()) {
            sLiveError = GeminiLiveAudio.lastError();
        }
    }

    /** Called from Rust (JNI, Java main thread): speaker only for one-shot alerts. */
    public void stormscopeLiveAudioStartPlayback() {
        GeminiLiveAudio.startPlaybackOnly();
        if (!GeminiLiveAudio.isRunning()) {
            sLiveError = GeminiLiveAudio.lastError();
        }
    }

    /** Called from Rust (JNI, Java main thread): dedicated speaker lane for alerts. */
    public void stormscopeAlertAudioStart() {
        sAlertError = null;
        GeminiLiveAudio.startAlertPlayback();
        if (!GeminiLiveAudio.isAlertRunning()) {
            sAlertError = GeminiLiveAudio.lastAlertError();
        }
    }

    /** Called from Rust (JNI): `idle`, `ready` or `error:<msg>` for alert playback. */
    public String stormscopeAlertAudioState() {
        String error = sAlertError;
        if (error != null) {
            sAlertError = null;
            return "error:" + error;
        }
        return GeminiLiveAudio.isAlertRunning() ? "ready" : "idle";
    }

    /** Called from Rust (JNI, Java main thread): release the alert playback lane. */
    public void stormscopeAlertAudioStop() {
        GeminiLiveAudio.stopAlertPlayback();
    }

    /** Called from Rust: queue 24 kHz PCM16 alert audio on the dedicated alert lane. */
    public void stormscopeAlertPlay(byte[] pcm) {
        GeminiLiveAudio.playAlert(pcm);
    }

    /** Called from Rust (JNI): `idle`, `permission`, `ready` or `error:<msg>`. */
    public String stormscopeLiveAudioState() {
        if (sLivePermissionPending) {
            return "permission";
        }
        String error = sLiveError;
        if (error != null) {
            sLiveError = null;
            return "error:" + error;
        }
        return GeminiLiveAudio.isRunning() ? "ready" : "idle";
    }

    /** Called from Rust (JNI, Java main thread): release mic and speaker. */
    public void stormscopeLiveAudioStop() {
        sLivePendingStart = false;
        sLivePermissionPending = false;
        GeminiLiveAudio.stop();
    }

    /** Called from Rust: pop one captured 16 kHz PCM16 chunk, or null. */
    public byte[] stormscopeLiveReadMic() {
        return GeminiLiveAudio.readMic();
    }

    /** Called from Rust: queue 24 kHz PCM16 model audio for playback. */
    public void stormscopeLivePlay(byte[] pcm) {
        GeminiLiveAudio.play(pcm);
    }

    /** Called from Rust: drop captured audio waiting in the queue. */
    public void stormscopeLiveFlushMic() {
        GeminiLiveAudio.flushMic();
    }

    /** Called from Rust: stop the current answer (the user interrupted). */
    public void stormscopeLiveFlushPlayback() {
        GeminiLiveAudio.flushPlayback();
    }

    /** Called from Rust: current microphone level 0..1 for the meter. */
    public float stormscopeLiveLevel() {
        return GeminiLiveAudio.level();
    }

    @Override
    public void onRequestPermissionsResult(int requestCode, String[] permissions, int[] grantResults) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults);
        if (requestCode == LOCATION_REQUEST) {
            startLocation(false);
        } else if (requestCode == NOTIFICATION_REQUEST && sPrefs != null) {
            boolean granted = grantResults.length > 0
                    && grantResults[0] == PackageManager.PERMISSION_GRANTED;
            if (granted) {
                StormWatchState.clearDisabled(this);
                sPrefs.edit().putBoolean("storm_watch_enabled", true).apply();
                startStormWatch();
            } else {
                sPrefs.edit().putBoolean("storm_watch_enabled", false).apply();
                Log.w(TAG, "Notification permission denied; Storm Watch not started");
                Toast.makeText(this,
                        "Storm Watch needs notification permission to run",
                        Toast.LENGTH_LONG).show();
            }
        } else if (requestCode == AUDIO_REQUEST) {
            sLivePermissionPending = false;
            boolean granted = grantResults.length > 0
                    && grantResults[0] == PackageManager.PERMISSION_GRANTED;
            if (granted && sLivePendingStart) {
                sLivePendingStart = false;
                GeminiLiveAudio.start();
                if (!GeminiLiveAudio.isRunning()) {
                    sLiveError = GeminiLiveAudio.lastError();
                }
            } else if (!granted && sLivePendingStart) {
                sLivePendingStart = false;
                sLiveError = "Microphone permission denied. Allow it in Android Settings.";
            }
        }
    }

    /**
     * Called from Rust (JNI, Java main thread): turn the opt-in background
     * watcher on or off. The service itself keeps the persistent notification
     * and owns a separate TTS engine, so it survives the Activity closing.
     */
    public void stormscopeSetStormWatch(boolean enabled) {
        if (sPrefs == null) {
            sPrefs = getSharedPreferences("stormscope", MODE_PRIVATE);
        }
        if (enabled) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU
                    && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
                    != PackageManager.PERMISSION_GRANTED) {
                // Do not persist "on" until the permission is granted; if the
                // process dies while the dialog is up the watcher must not come
                // back invisible on the next launch.
                requestPermissions(
                        new String[]{Manifest.permission.POST_NOTIFICATIONS},
                        NOTIFICATION_REQUEST);
            } else {
                StormWatchState.clearDisabled(this);
                sPrefs.edit().putBoolean("storm_watch_enabled", true).apply();
                startStormWatch();
            }
        } else {
            sPrefs.edit().putBoolean("storm_watch_enabled", false).apply();
            StormWatchService.stop(this);
        }
    }

    /**
     * Start the foreground watcher and ask for the battery-optimization
     * exemption it needs to keep polling while the screen is off. The prompt
     * only appears when the user turns Storm Watch on and the app is not
     * already exempt.
     */
    private void startStormWatch() {
        try {
            StormWatchService.start(this);
        } catch (Exception e) {
            Log.w(TAG, "Storm Watch could not start: " + e);
        }
        requestBatteryOptimizationExemption();
    }

    private void requestBatteryOptimizationExemption() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.M) {
            return;
        }
        PowerManager power = getSystemService(PowerManager.class);
        if (power == null || power.isIgnoringBatteryOptimizations(getPackageName())) {
            return;
        }
        try {
            startActivity(new Intent(
                    Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
                    Uri.parse("package:" + getPackageName())));
        } catch (Exception error) {
            // Some OEM builds do not implement the direct request; open the
            // optimization list instead so the user can exempt Stormscope.
            try {
                startActivity(new Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS));
            } catch (Exception ignored) {
            }
            Log.w(TAG, "Battery optimization request failed: " + error);
        }
    }

    /** Called from Rust (JNI, UI thread): the persisted Storm Watch toggle. */
    public boolean stormscopeStormWatchEnabled() {
        if (sPrefs == null) {
            sPrefs = getSharedPreferences("stormscope", MODE_PRIVATE);
        }
        return sPrefs.getBoolean("storm_watch_enabled", false);
    }

    private boolean hasLocationPermission() {
        return checkSelfPermission(Manifest.permission.ACCESS_FINE_LOCATION) == PackageManager.PERMISSION_GRANTED
                || checkSelfPermission(Manifest.permission.ACCESS_COARSE_LOCATION) == PackageManager.PERMISSION_GRANTED;
    }

    /**
     * Start one burst of location updates. {@code fresh} discards the cached
     * fix first and only accepts a recent last-known location, so a manual
     * "locate me" does not snap to yesterday's position.
     */
    private void startLocation(boolean fresh) {
        if (!hasLocationPermission()) {
            // Ask once at launch; a manual request may ask again (the system
            // stops showing the dialog after "don't ask again").
            if (!sPermissionAsked || fresh) {
                sPermissionAsked = true;
                requestPermissions(new String[]{
                        Manifest.permission.ACCESS_FINE_LOCATION,
                        Manifest.permission.ACCESS_COARSE_LOCATION
                }, LOCATION_REQUEST);
            }
            return;
        }

        if (fresh) {
            sLocation = null;
        }

        LocationManager lm = (LocationManager) getSystemService(Context.LOCATION_SERVICE);
        if (lm == null) {
            return;
        }
        if (sListener == null) {
            sListener = new LocationListener() {
                @Override
                public void onLocationChanged(Location location) {
                    accept(location);
                }

                @Override
                public void onProviderEnabled(String provider) {
                }

                @Override
                public void onProviderDisabled(String provider) {
                }

                @Override
                public void onStatusChanged(String provider, int status, Bundle extras) {
                }
            };
            try {
                lm.requestLocationUpdates(LocationManager.GPS_PROVIDER, 3000L, 0f, sListener);
            } catch (Exception ignored) {
                // No GPS (or precise permission denied): the network provider
                // below may still deliver a coarse fix.
            }
            try {
                lm.requestLocationUpdates(LocationManager.NETWORK_PROVIDER, 5000L, 0f, sListener);
            } catch (Exception ignored) {
            }
            sManager = lm;
        }

        // Seed from the last known fix so the first frame already has
        // something. Ten minutes at launch, one minute for a manual refresh.
        long maxAge = fresh ? 60_000L : 10 * 60_000L;
        for (String provider : new String[]{
                LocationManager.GPS_PROVIDER,
                LocationManager.NETWORK_PROVIDER,
                LocationManager.PASSIVE_PROVIDER
        }) {
            try {
                Location last = lm.getLastKnownLocation(provider);
                if (last != null && System.currentTimeMillis() - last.getTime() < maxAge) {
                    accept(last);
                    break;
                }
            } catch (Exception ignored) {
            }
        }
    }

    private static void accept(Location location) {
        if (location == null) {
            return;
        }
        sLocation = new double[]{location.getLatitude(), location.getLongitude()};
        SharedPreferences prefs = sPrefs;
        if (prefs != null) {
            prefs.edit()
                    .putLong("last_lat_bits",
                            Double.doubleToRawLongBits(location.getLatitude()))
                    .putLong("last_lon_bits",
                            Double.doubleToRawLongBits(location.getLongitude()))
                    .putLong("last_fix_ms", System.currentTimeMillis())
                    .apply();
        }
        // The watcher polls once a minute; writing every 3-5 s GPS callback
        // would be needless main-thread disk I/O. onPause/onDestroy force the
        // final fix, so a 30 s cadence still leaves the service with a fresh
        // point when the app closes.
        long now = SystemClock.elapsedRealtime();
        if (sLastStormWatchLocationWrite == 0
                || now - sLastStormWatchLocationWrite >= STORM_WATCH_LOCATION_WRITE_MS) {
            sLastStormWatchLocationWrite = now;
            writeStormWatchState();
        }
    }

    /** Publish the latest fix and visibility for the isolated :watch service. */
    private static void writeStormWatchState() {
        StormWatchState.write(sContext, sLocation, sForeground);
    }

    /**
     * Seed the watcher's state from the persisted fix after an update. Only do
     * this when the state file has no fix yet: it may already be newer than
     * the SharedPreferences copy.
     */
    private static void seedStormWatchState() {
        if (sContext == null || sPrefs == null) {
            return;
        }
        StormWatchState.Snapshot state = StormWatchState.read(sContext);
        long now = SystemClock.elapsedRealtime();
        boolean stateFresh = !Double.isNaN(state.lat) && !Double.isNaN(state.lon)
                && state.writtenAtMs > 0
                && now - state.writtenAtMs >= 0
                && now - state.writtenAtMs < StormWatchState.MAX_FIX_AGE_MS;
        if (stateFresh) {
            return;
        }
        long lastFix = sPrefs.getLong("last_fix_ms", 0L);
        if (lastFix <= 0L
                || System.currentTimeMillis() - lastFix > StormWatchState.MAX_FIX_AGE_MS) {
            // Too old to be trusted after a reboot or a long background spell.
            StormWatchState.clear(sContext);
            return;
        }
        double lat = Double.longBitsToDouble(sPrefs.getLong(
                "last_lat_bits", Double.doubleToRawLongBits(Double.NaN)));
        double lon = Double.longBitsToDouble(sPrefs.getLong(
                "last_lon_bits", Double.doubleToRawLongBits(Double.NaN)));
        if (!Double.isNaN(lat) && !Double.isNaN(lon)) {
            StormWatchState.write(sContext, new double[]{lat, lon}, sForeground);
        }
    }

    /**
     * Called from Rust (JNI, UI thread): the latest fix as {lat, lon}, or
     * null while none has arrived.
     */
    public double[] stormscopeLocation() {
        return sLocation;
    }

    /**
     * Called from Rust (JNI, UI thread): discard the cached fix synchronously
     * before posting an async refresh, so polling cannot immediately re-read
     * the stale fix.
     */
    public void stormscopeClearLocation() {
        sLocation = null;
    }

    /** Called from Rust (JNI, Java main thread): ask for a fresh fix. */
    public void stormscopeRequestLocation() {
        startLocation(true);
    }

    /** Called from Rust (JNI, Java main thread): stop the update burst. */
    public void stormscopeStopLocation() {
        LocationManager lm = sManager;
        LocationListener listener = sListener;
        if (lm != null && listener != null) {
            try {
                lm.removeUpdates(listener);
            } catch (Exception ignored) {
            }
        }
        sManager = null;
        sListener = null;
    }
}
