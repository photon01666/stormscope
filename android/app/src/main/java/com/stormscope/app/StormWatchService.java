package com.stormscope.app;

import android.Manifest;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.RectF;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.content.pm.ServiceInfo;
import android.media.AudioAttributes;
import android.net.Uri;
import android.service.notification.StatusBarNotification;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.SystemClock;
import android.speech.tts.TextToSpeech;
import android.util.Log;
import android.view.View;
import android.widget.RemoteViews;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.BufferedReader;
import java.io.File;
import java.io.FileInputStream;
import java.io.InputStreamReader;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.time.OffsetDateTime;
import java.time.ZoneId;
import java.time.format.DateTimeFormatter;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Comparator;
import java.util.HashSet;
import java.util.List;
import java.util.Locale;
import java.util.Set;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.TimeUnit;

/**
 * Opt-in Storm Watch: a foreground service that keeps polling the last GPS
 * point while Stormscope is closed and speaks new warnings/watches with its
 * own TTS engine. The foreground notification is the only persistent UI.
 *
 * Runs in the isolated :watch process (see AndroidManifest.xml), so tearing
 * down the GameActivity and its native event loop can never ANR the watcher.
 */
public class StormWatchService extends Service {
    static final String ACTION_START = "com.stormscope.app.STORM_WATCH_START";
    static final String ACTION_STOP = "com.stormscope.app.STORM_WATCH_STOP";
    static final String ACTION_REPOST = "com.stormscope.app.STORM_WATCH_REPOST";
    private static final String TAG = "stormscope";
    /**
     * Service-local preferences. The service runs in the :watch process, so
     * it must not share a SharedPreferences file with the UI process: Android
     * caches one copy per process and concurrent writers clobber each other.
     * The UI's cross-process GPS/visibility state lives in StormWatchState.
     */
    private static final String PREFS = "storm_watch";
    private static final String CHANNEL = "storm_watch";
    /// High-importance channel for per-alert popups (heads-up + sound).
    private static final String ALERT_CHANNEL = "severe_alerts";
    /// Cap so one multi-product outbreak can't flood the shade.
    private static final int MAX_ALERT_NOTIFS = 6;
    private static final int NOTIFICATION_ID = 0x5701;
    private static final String ALERT_TAG_PREFIX = "storm-alert:";
    private static final int ALERT_NOTIFICATION_ID = 2;
    private static final int REPOST_REQUEST_CODE = 2;
    private static final long POLL_SECONDS = 60;
    /** The persistent notification stops claiming current weather past this age. */
    private static final long WEATHER_LINE_STALE_MS = 30 * 60_000L;
    /**
     * The UI writes a foreground heartbeat every 60 s while it is open. Two
     * missed heartbeats mean the UI process died without calling onPause, so
     * the watcher should treat itself as background and speak alerts.
     */
    private static final long FOREGROUND_STALE_MS = 2 * 60_000L;
    /**
     * A station observation older than this is no longer presented as
     * "current": the notification falls back to Open-Meteo rather than
     * repeating last hour's temperature/sky.
     */
    private static final long OBSERVATION_FRESH_MS = 10 * 60_000L;
    private static final double RADIUS_KM = 50.0 * 1.609344;
    private static final int MAX_SPOKEN = 3;

    private final DateTimeFormatter timeFmt =
            DateTimeFormatter.ofPattern("h:mm a", Locale.US);
    private final ArrayDeque<String> pendingSpeech = new ArrayDeque<>();
    /** Last successful current-weather line, shown in the notification. */
    private volatile String weatherLine;
    /** Latest condition code, used to pick the animated notification glyph. */
    private volatile int lastWeatherCode = -1;
    private volatile boolean lastIsDay = true;
    /** Wall-clock time of the last successful weather line. */
    private volatile long weatherLineAtMs;
    /** True once this instance has successfully promoted to the foreground. */
    private volatile boolean foregroundStarted;
    /** Signature of the last notification actually posted. */
    private volatile String renderedSignature;
    /** Night glyph cached by lunar-phase bucket. */
    private Bitmap cachedMoonBitmap;
    private int cachedMoonBucket = Integer.MIN_VALUE;

    /** Safe string getter that treats JSON null as missing rather than `"null"`. */
    private static String optStr(JSONObject obj, String key, String fallback) {
        return (obj == null || obj.isNull(key)) ? fallback : obj.optString(key, fallback);
    }

    /** Cached NWS surface observation text and station URL. */
    private volatile String nwsCondition;
    private volatile long nwsConditionAt;
    private volatile String nwsStationUrl;
    private volatile long nwsStationAt;
    private volatile double nwsStationLat = Double.NaN;
    private volatile double nwsStationLon = Double.NaN;
    /**
     * Measurements from the same NWS station the forecast's Current
     * conditions panel uses. Keeping temperature and wind on that source
     * stops the notification and the in-app panel disagreeing by a couple of
     * degrees because one was a model grid and the other a real observation.
     */
    private volatile double nwsTemperatureC = Double.NaN;
    private volatile double nwsWindKmh = Double.NaN;
    private volatile double nwsWindDirectionDeg = Double.NaN;
    /** When the station measurements were last refreshed. */
    private volatile long nwsMeasuredAt;
    /** Day/night flag from the NWS observation's icon path. */
    private volatile boolean nwsIsDay = true;

    private SharedPreferences prefs;
    private Handler main;
    private ScheduledExecutorService poller;
    private volatile boolean polling;
    private volatile boolean destroyed;
    private volatile boolean ttsReady;
    private volatile TextToSpeech tts;

    public static void start(Context context) {
        Intent intent = new Intent(context, StormWatchService.class).setAction(ACTION_START);
        context.startForegroundService(intent);
    }

    public static void stop(Context context) {
        // Deliver ACTION_STOP so the service clears its own (service-process)
        // enable flag before dying. A bare stopService leaves that flag set,
        // which made the two preference copies drift apart.
        Intent intent = new Intent(context, StormWatchService.class).setAction(ACTION_STOP);
        try {
            context.startForegroundService(intent);
        } catch (Exception e) {
            // Starting a foreground service from the background is refused on
            // Android 12+. Still leave a marker so the UI reconciles its flag.
            StormWatchState.markDisabled(context);
            context.stopService(new Intent(context, StormWatchService.class));
        }
    }

    /**
     * True when the persistent notification can actually be shown: the
     * runtime permission (API 33+), the app-wide switch, and the channel are
     * all live. Running the watcher while this is false silently drops every
     * alert, so callers must not start it.
     */
    static boolean notificationsEnabled(Context context) {
        if (context == null) {
            return false;
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU
                && context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
                != PackageManager.PERMISSION_GRANTED) {
            return false;
        }
        NotificationManager nm = context.getSystemService(NotificationManager.class);
        if (nm == null || !nm.areNotificationsEnabled()) {
            return false;
        }
        NotificationChannel channel = nm.getNotificationChannel(CHANNEL);
        if (channel != null && channel.getImportance() == NotificationManager.IMPORTANCE_NONE) {
            return false;
        }
        // The per-alert channel must also be live, or warnings are invisible
        // even though the persistent notification still shows.
        NotificationChannel alerts = nm.getNotificationChannel(ALERT_CHANNEL);
        return alerts == null || alerts.getImportance() != NotificationManager.IMPORTANCE_NONE;
    }

    @Override
    public void onCreate() {
        super.onCreate();
        prefs = getSharedPreferences(PREFS, MODE_PRIVATE);
        main = new Handler(Looper.getMainLooper());
        createChannel();
        initTts();
        poller = Executors.newSingleThreadScheduledExecutor(runnable -> {
            Thread thread = new Thread(runnable, "storm-watch");
            thread.setDaemon(true);
            return thread;
        });
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        String action = intent == null ? null : intent.getAction();
        if (ACTION_STOP.equals(action)) {
            promoteBeforeStopIfNeeded();
            prefs.edit().putBoolean("storm_watch_enabled", false).apply();
            // The UI process owns its own enable flag; leave a marker it can
            // consume so the next app launch does not restart the watcher.
            StormWatchState.markDisabled(this);
            cancelAlertNotifications();
            stopForeground(STOP_FOREGROUND_REMOVE);
            foregroundStarted = false;
            stopSelf();
            return START_NOT_STICKY;
        }
        if (ACTION_REPOST.equals(action)) {
            // Android 14+ lets the user dismiss the ongoing notification. Only
            // repost from an instance that is already foreground: a delete
            // intent delivered to a freshly created background service must
            // not attempt a foreground promotion.
            if (!prefs.getBoolean("storm_watch_enabled", false)
                    || !notificationsEnabled(this)
                    || !foregroundStarted) {
                cancelPersistentNotification();
                stopSelf();
                return START_NOT_STICKY;
            }
            WeatherDisplay display = currentWeather();
            updateNotification(display.line, display.code, display.isDay, true);
            return START_STICKY;
        }
        // A real start intent means the user (or BootReceiver) enabled Storm
        // Watch. Keep the service-local preference in sync so a sticky restart
        // with a null intent resumes, while a disabled watcher stays stopped.
        if (intent != null) {
            prefs.edit().putBoolean("storm_watch_enabled", true).apply();
        }
        if (!prefs.getBoolean("storm_watch_enabled", false)) {
            promoteBeforeStopIfNeeded();
            stopSelf();
            return START_NOT_STICKY;
        }
        WeatherDisplay display = currentWeather();
        showForeground(display.line, display.code, display.isDay);
        startPolling();
        return START_STICKY;
    }

    /** Promote with the foreground type declared in the manifest. */
    private void ensureForeground(Notification notification) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(NOTIFICATION_ID, notification,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC);
        } else {
            startForeground(NOTIFICATION_ID, notification);
        }
        foregroundStarted = true;
    }

    /** Post the first persistent notification and remember its signature. */
    private void showForeground(String line, int code, boolean isDay) {
        ensureForeground(notification(line, code, isDay));
        renderedSignature = notificationSignature(line, code, isDay);
    }

    /**
     * A service started with startForegroundService() must call
     * startForeground() before it can legally stop. Stop can reach a
     * freshly created instance (UI toggle while :watch is not running, or
     * Stop tapped on a lingering notification after process death), so
     * promote with the same typed dataSync call a normal start uses before
     * the stop sequence removes the service.
     */
    private void promoteBeforeStopIfNeeded() {
        if (foregroundStarted) {
            return;
        }
        try {
            WeatherDisplay display = currentWeather();
            ensureForeground(notification(display.line, display.code, display.isDay));
        } catch (Exception e) {
            Log.w(TAG, "Storm Watch stop-path promotion failed", e);
        }
    }

    @Override
    public void onDestroy() {
        destroyed = true;
        polling = false;
        foregroundStarted = false;
        if (poller != null) {
            poller.shutdownNow();
            poller = null;
        }
        NotificationManager nm = getSystemService(NotificationManager.class);
        if (nm != null) {
            // Make sure an in-flight poll cannot leave a ghost notification
            // behind after the service is gone.
            nm.cancel(NOTIFICATION_ID);
        }
        TextToSpeech engine = tts;
        tts = null;
        ttsReady = false;
        if (engine != null) {
            try {
                engine.stop();
                engine.shutdown();
            } catch (Exception ignored) {
            }
        }
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    private void startPolling() {
        if (polling) {
            return;
        }
        polling = true;
        poller.scheduleWithFixedDelay(() -> {
            try {
                poll();
            } catch (Exception e) {
                Log.w(TAG, "Storm Watch poll failed", e);
            }
        }, 0, POLL_SECONDS, TimeUnit.SECONDS);
    }

    // ------------------------------------------------------------------
    // Foreground notification

    private void createChannel() {
        NotificationManager nm = getSystemService(NotificationManager.class);
        if (nm == null) {
            return;
        }
        if (nm.getNotificationChannel(CHANNEL) == null) {
            NotificationChannel channel = new NotificationChannel(
                    CHANNEL, "Storm Watch", NotificationManager.IMPORTANCE_LOW);
            channel.setDescription("Keeps Stormscope watching for severe warnings in the background");
            channel.setShowBadge(false);
            channel.setSound(null, null);
            channel.enableVibration(false);
            nm.createNotificationChannel(channel);
        }
        if (nm.getNotificationChannel(ALERT_CHANNEL) == null) {
            // IMPORTANCE_HIGH is what makes a notification pop up (heads-up)
            // with sound and vibration instead of sitting silently in the shade.
            NotificationChannel alerts = new NotificationChannel(
                    ALERT_CHANNEL, "Severe alerts", NotificationManager.IMPORTANCE_HIGH);
            alerts.setDescription("Pops up when a new warning or watch is issued near you");
            alerts.enableVibration(true);
            alerts.setVibrationPattern(new long[]{0, 400, 200, 400});
            alerts.setLightColor(0xFFFF3B30);
            alerts.setShowBadge(true);
            nm.createNotificationChannel(alerts);
        }
    }

    private Notification notification(String line, int code, boolean isDay) {
        // Tapping the persistent notification opens the NWS forecast page.
        Intent open = new Intent(this, MainActivity.class)
                .setAction("com.stormscope.app.OPEN_FORECAST")
                .setData(Uri.parse("stormscope://storm-watch/forecast"))
                .setFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP)
                .putExtra(MainActivity.EXTRA_AI_BRIEF, true);
        PendingIntent content = PendingIntent.getActivity(
                this, 0, open,
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);

        // A custom layout is the only way to make the notification text
        // substantially larger than the platform default. The ViewFlipper
        // alternates two frames of the current-conditions glyph.
        RemoteViews views = new RemoteViews(getPackageName(), R.layout.notification_storm_watch);
        if (!isDay && (code == 0 || code == 1 || code == 2)) {
            // The night glyph is the real lunar phase, not a generic crescent.
            Bitmap moon = moonBitmap();
            views.setImageViewBitmap(R.id.storm_watch_icon_a, moon);
            views.setImageViewBitmap(R.id.storm_watch_icon_b, moon);
        } else {
            int[] frames = weatherFrames(code, isDay);
            views.setImageViewResource(R.id.storm_watch_icon_a, frames[0]);
            views.setImageViewResource(R.id.storm_watch_icon_b, frames[1]);
        }
        views.setTextViewText(R.id.storm_watch_body, line == null ? "" : line);
        views.setViewVisibility(
                R.id.storm_watch_body,
                line == null || line.trim().isEmpty() ? View.GONE : View.VISIBLE);

        // Android 14+ lets the user dismiss even an ongoing foreground-service
        // notification, so give the shade a real off switch instead of relying
        // on the old assumption that it cannot be dismissed. Dismissing the
        // notification reposts it; only the Stop action disables the watcher.
        Intent stop = new Intent(this, StormWatchService.class)
                .setAction(ACTION_STOP)
                .setData(Uri.parse("stormscope://storm-watch/stop"));
        PendingIntent stopIntent = PendingIntent.getForegroundService(
                this, 1, stop,
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        Intent repost = new Intent(this, StormWatchService.class)
                .setAction(ACTION_REPOST)
                .setData(Uri.parse("stormscope://storm-watch/repost"));
        PendingIntent repostIntent = PendingIntent.getService(
                this, REPOST_REQUEST_CODE, repost,
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);

        Notification.Builder builder = new Notification.Builder(this, CHANNEL)
                .setSmallIcon(R.drawable.ic_stat_stormscope)
                .setContentTitle("Storm Watch")
                .setContentText(line == null ? "" : line)
                .setStyle(new Notification.DecoratedCustomViewStyle())
                .setCustomContentView(views)
                .setCustomBigContentView(views)
                .setContentIntent(content)
                .setDeleteIntent(repostIntent)
                .setCategory(Notification.CATEGORY_SERVICE)
                .setShowWhen(false)
                .setVisibility(Notification.VISIBILITY_PUBLIC)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .addAction(android.R.drawable.ic_menu_close_clear_cancel, "Stop", stopIntent);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            // A watcher started from BOOT_COMPLETED is background-started; show
            // its notification immediately instead of allowing the ~10 s defer.
            builder.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE);
        }
        return builder.build();
    }

    /** True when an active NWS alert text contains any of the given words. */
    private static boolean hasAlert(JSONArray features, String... words) {
        for (int i = 0; i < features.length(); i++) {
            JSONObject props = features.optJSONObject(i) == null
                    ? null : features.optJSONObject(i).optJSONObject("properties");
            if (props == null) {
                continue;
            }
            String event = optStr(props, "event", "").toLowerCase(Locale.US);
            for (String word : words) {
                if (event.contains(word)) {
                    return true;
                }
            }
        }
        return false;
    }

    /** The real lunar phase, 0 = new, 0.5 = full, 0.75 = last quarter. */
    private static double moonPhase() {
        double jd = System.currentTimeMillis() / 1000.0 / 86_400.0 + 2_440_587.5;
        double phase = ((jd - 2_451_550.097_66) / 29.530_588_853) % 1.0;
        return phase < 0.0 ? phase + 1.0 : phase;
    }

    private static int moonBucket() {
        return ((int) (moonPhase() * 16.0)) % 16;
    }

    /** Reuse the moon bitmap until the phase bucket changes. */
    private synchronized Bitmap moonBitmap() {
        int bucket = moonBucket();
        if (cachedMoonBitmap == null || bucket != cachedMoonBucket) {
            cachedMoonBitmap = moonPhaseBitmap(192);
            cachedMoonBucket = bucket;
        }
        return cachedMoonBitmap;
    }

    /** Draw the lunar phase into a notification bitmap. */
    private static Bitmap moonPhaseBitmap(int size) {
        Bitmap bitmap = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888);
        Canvas canvas = new Canvas(bitmap);
        float c = size / 2.0f;
        float r = size * 0.38f;
        double phase = moonPhase();
        double rx = r * Math.cos(2.0 * Math.PI * phase);
        boolean waxing = phase < 0.5;
        Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
        paint.setStyle(Paint.Style.FILL);

        paint.setColor(0xFF333333);
        canvas.drawCircle(c, c, r, paint);

        canvas.save();
        if (waxing) {
            canvas.clipRect(c, c - r, c + r, c + r);
        } else {
            canvas.clipRect(c - r, c - r, c, c + r);
        }
        paint.setColor(0xFFE8E8E8);
        canvas.drawCircle(c, c, r, paint);
        if (rx >= 0.0) {
            paint.setColor(0xFF333333);
            canvas.drawOval(new RectF(c - (float) rx, c - r, c + (float) rx, c + r), paint);
        }
        canvas.restore();

        if (rx < 0.0) {
            canvas.save();
            if (waxing) {
                canvas.clipRect(c - r, c - r, c, c + r);
            } else {
                canvas.clipRect(c, c - r, c + r, c + r);
            }
            paint.setColor(0xFFE8E8E8);
            canvas.drawOval(new RectF(c + (float) rx, c - r, c - (float) rx, c + r), paint);
            canvas.restore();
        }

        paint.setStyle(Paint.Style.STROKE);
        paint.setStrokeWidth(Math.max(1.0f, size * 0.018f));
        paint.setColor(0xFF777777);
        canvas.drawCircle(c, c, r, paint);
        return bitmap;
    }

    /** Two frames for the notification glyph, keyed off the Open-Meteo code. */
    private static int[] weatherFrames(int code, boolean isDay) {
        if (code < 0) {
            return new int[]{R.drawable.wx_cloudy_0, R.drawable.wx_cloudy_1};
        }
        if (code == 0) {
            return isDay
                    ? new int[]{R.drawable.wx_clear_0, R.drawable.wx_clear_1}
                    : new int[]{R.drawable.wx_night_0, R.drawable.wx_night_1};
        }
        if (code <= 2) {
            return isDay
                    ? new int[]{R.drawable.wx_partly_0, R.drawable.wx_partly_1}
                    : new int[]{R.drawable.wx_night_0, R.drawable.wx_night_1};
        }
        if (code == 3) {
            return new int[]{R.drawable.wx_cloudy_0, R.drawable.wx_cloudy_1};
        }
        if (code <= 48) {
            return new int[]{R.drawable.wx_fog_0, R.drawable.wx_fog_1};
        }
        if (code <= 67 || (code >= 80 && code <= 82)) {
            return new int[]{R.drawable.wx_rain_0, R.drawable.wx_rain_1};
        }
        if (code <= 77 || (code >= 85 && code <= 86)) {
            return new int[]{R.drawable.wx_snow_0, R.drawable.wx_snow_1};
        }
        if (code >= 95) {
            return new int[]{R.drawable.wx_storm_0, R.drawable.wx_storm_1};
        }
        return new int[]{R.drawable.wx_cloudy_0, R.drawable.wx_cloudy_1};
    }

    /** Refresh the persistent notification's line (current weather…). */
    private void updateNotification(String line, int code, boolean isDay, boolean force) {
        if (destroyed) {
            return;
        }
        NotificationManager nm = getSystemService(NotificationManager.class);
        if (nm == null) {
            return;
        }
        String signature = notificationSignature(line, code, isDay);
        if (!force && signature.equals(renderedSignature) && isNotificationActive(nm)) {
            return;
        }
        nm.notify(NOTIFICATION_ID, notification(line, code, isDay));
        renderedSignature = signature;
    }

    /** True while this app still has the persistent notification posted. */
    private boolean isNotificationActive(NotificationManager nm) {
        try {
            StatusBarNotification[] active = nm.getActiveNotifications();
            if (active != null) {
                for (StatusBarNotification notification : active) {
                    if (notification.getId() == NOTIFICATION_ID) {
                        return true;
                    }
                }
            }
        } catch (Exception e) {
            Log.w(TAG, "active notification query failed: " + e);
        }
        return false;
    }

    private void cancelPersistentNotification() {
        NotificationManager nm = getSystemService(NotificationManager.class);
        if (nm != null) {
            nm.cancel(NOTIFICATION_ID);
        }
    }

    /** The explicit Stop action clears every alert notification this watcher posted. */
    private void cancelAlertNotifications() {
        cancelAlerts(null);
    }

    /** Successful poll: drop alerts the NWS feed no longer reports. */
    private void cancelStaleAlerts(Set<String> liveIds) {
        cancelAlerts(liveIds);
    }

    private void cancelAlerts(Set<String> liveIds) {
        NotificationManager nm = getSystemService(NotificationManager.class);
        if (nm == null) {
            return;
        }
        try {
            StatusBarNotification[] active = nm.getActiveNotifications();
            if (active == null) {
                return;
            }
            for (StatusBarNotification notification : active) {
                String tag = notification.getTag();
                if (tag == null || !tag.startsWith(ALERT_TAG_PREFIX)) {
                    continue;
                }
                String id = tag.substring(ALERT_TAG_PREFIX.length());
                if (liveIds == null || !liveIds.contains(id)) {
                    nm.cancel(tag, notification.getId());
                }
            }
        } catch (Exception e) {
            Log.w(TAG, "alert notification cleanup failed: " + e);
        }
    }

    /** Current display state, neutral once the last good weather line is stale. */
    private WeatherDisplay currentWeather() {
        long now = System.currentTimeMillis();
        if (weatherLine != null && weatherLineAtMs > 0
                && now - weatherLineAtMs <= WEATHER_LINE_STALE_MS) {
            return new WeatherDisplay(weatherLine, lastWeatherCode, lastIsDay);
        }
        return new WeatherDisplay("Current weather unavailable", -1, true);
    }

    private static String notificationSignature(String line, int code, boolean isDay) {
        return (line == null ? "" : line) + "|" + code + "|" + isDay + "|" + iconKey(code, isDay);
    }

    private static String iconKey(int code, boolean isDay) {
        if (!isDay && (code == 0 || code == 1 || code == 2)) {
            return "moon:" + moonBucket();
        }
        return code + ":" + isDay;
    }

    /**
     * Heads-up text notification for one new alert: event as the title, the
     * area/expiry as the collapsed line and the full spoken announcement as
     * the expanded text. Tapping opens Stormscope.
     */
    private boolean postAlert(Alert a) {
        if (destroyed) {
            return false;
        }
        NotificationManager nm = getSystemService(NotificationManager.class);
        if (nm == null) {
            return false;
        }
        Intent open = new Intent(this, MainActivity.class)
                .setAction("com.stormscope.app.OPEN_ALERT")
                .setData(Uri.parse("stormscope://alert/" + Uri.encode(a.id)))
                .setFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP)
                .putExtra(MainActivity.EXTRA_ALERT_ID, a.id);
        PendingIntent content = PendingIntent.getActivity(
                this, a.id.hashCode(), open,
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        String collapsed = a.area;
        if (a.area.length() > 90) {
            collapsed = a.area.substring(0, 90) + "\u2026";
        }
        String expiry = formatTime(a.expires);
        if (!expiry.isEmpty()) {
            collapsed = collapsed + " \u00b7 expires " + expiry;
        }
        Notification notification = new Notification.Builder(this, ALERT_CHANNEL)
                .setSmallIcon(R.drawable.ic_stat_alert)
                .setContentTitle(a.event)
                .setContentText(collapsed)
                .setStyle(new Notification.BigTextStyle().bigText(announcement(a)))
                .setContentIntent(content)
                .setAutoCancel(true)
                .setCategory(Notification.CATEGORY_ALARM)
                .setOnlyAlertOnce(true)
                .build();
        try {
            nm.notify(ALERT_TAG_PREFIX + a.id, ALERT_NOTIFICATION_ID, notification);
            Log.i(TAG, "Storm Watch posted alert notification: " + a.event);
            return true;
        } catch (Exception e) {
            Log.w(TAG, "alert notification failed: " + e);
            return false;
        }
    }

    // ------------------------------------------------------------------
    // TTS

    private void initTts() {
        tts = new TextToSpeech(this, status -> {
            if (status != TextToSpeech.SUCCESS) {
                Log.w(TAG, "Storm Watch TTS init failed: " + status);
                return;
            }
            TextToSpeech engine = tts;
            if (engine == null) {
                return;
            }
            int language = engine.setLanguage(Locale.US);
            if (language == TextToSpeech.LANG_MISSING_DATA
                    || language == TextToSpeech.LANG_NOT_SUPPORTED) {
                Log.w(TAG, "Storm Watch US English voice unavailable");
            }
            engine.setSpeechRate(1.0f);
            engine.setPitch(1.0f);
            engine.setAudioAttributes(new AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_ALARM)
                    .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                    .build());
            synchronized (pendingSpeech) {
                ttsReady = true;
                while (!pendingSpeech.isEmpty()) {
                    speakNow(pendingSpeech.removeFirst());
                }
            }
            Log.i(TAG, "Storm Watch TTS ready");
        });
    }

    private void speak(String text) {
        if (text == null || text.trim().isEmpty()) {
            return;
        }
        // The watcher runs in the isolated :watch process, where the UI's
        // native Gemini audio bridge is not available. Background alerts use
        // the system TTS engine.
        synchronized (pendingSpeech) {
            if (!ttsReady || tts == null) {
                if (pendingSpeech.size() >= 8) {
                    pendingSpeech.removeFirst();
                }
                pendingSpeech.addLast(text);
                return;
            }
            speakNow(text);
        }
    }

    private void speakNow(String text) {
        TextToSpeech engine = tts;
        if (engine == null) {
            return;
        }
        main.post(() -> {
            TextToSpeech current = tts;
            if (current != null) {
                Log.i(TAG, "Storm Watch speaking: " + text);
                current.speak(text, TextToSpeech.QUEUE_ADD, null,
                        "storm-watch-" + System.nanoTime());
            }
        });
    }

    // ------------------------------------------------------------------
    // Poll + filter

    private void poll() {
        if (destroyed) {
            return;
        }
        if (!prefs.getBoolean("storm_watch_enabled", false)) {
            stopSelf();
            return;
        }
        if (!notificationsEnabled(this)) {
            // The notification is the only UI and the delivery path for every
            // alert. Running without it would silently drop warnings, so stop
            // rather than pretend the watcher is alive.
            Log.w(TAG, "Notifications disabled; stopping Storm Watch instead of running silently");
            stopSelf();
            return;
        }
        // The UI process owns the GPS fix and the foreground flag; it writes
        // them to StormWatchState because this service lives in :watch.
        StormWatchState.Snapshot state = StormWatchState.read(this);
        double lat = state.lat;
        double lon = state.lon;
        long foregroundAge = SystemClock.elapsedRealtime() - state.writtenAtMs;
        boolean appForeground = state.foreground
                && foregroundAge >= 0
                && foregroundAge < FOREGROUND_STALE_MS;
        // Optional point override (used to verify popups against a real
        // warning without moving the device's GPS fix).
        double oLat = Double.longBitsToDouble(
                prefs.getLong("alert_lat_bits", Double.doubleToRawLongBits(Double.NaN)));
        double oLon = Double.longBitsToDouble(
                prefs.getLong("alert_lon_bits", Double.doubleToRawLongBits(Double.NaN)));
        if (!Double.isNaN(oLat) && !Double.isNaN(oLon)) {
            lat = oLat;
            lon = oLon;
        }
        if (Double.isNaN(lat) || Double.isNaN(lon)) {
            Log.i(TAG, "Storm Watch waiting for a GPS fix");
            updateNotification("Waiting for a GPS fix", -1, true, false);
            return;
        }
        VoicePrefs voice = readVoicePrefs();

        JSONArray features = null;
        try {
            features = new JSONObject(fetch(lat, lon)).optJSONArray("features");
        } catch (Exception e) {
            Log.w(TAG, "Storm Watch fetch failed: " + e);
        }
        boolean thunderNearby = features != null && hasAlert(features, "thunderstorm", "tornado", "severe");
        boolean wetNearby = features != null && hasAlert(features, "flood", "rain", "shower");

        // The persistent notification doubles as a current-conditions readout;
        // refresh it even while the app is foreground. NWS alerts override a
        // coarse model "overcast" code when storms/rain are actually nearby.
        String weather = weatherSummary(lat, lon, thunderNearby, wetNearby);
        if (weather != null) {
            weatherLine = weather;
            weatherLineAtMs = System.currentTimeMillis();
        }
        WeatherDisplay display = currentWeather();
        updateNotification(display.line, display.code, display.isDay, false);
        if (features == null) {
            return;
        }
        Log.i(TAG, "Storm Watch polled " + features.length() + " point alerts");

        Set<String> seen = new HashSet<>(
                prefs.getStringSet("storm_watch_seen", Collections.emptySet()));
        boolean baseline = prefs.getBoolean("storm_watch_baseline", false);
        Set<String> observed = new HashSet<>();
        Set<String> observedIds = new HashSet<>();
        List<Alert> fresh = new ArrayList<>();

        for (int i = 0; i < features.length(); i++) {
            JSONObject feature = features.optJSONObject(i);
            if (feature == null) {
                continue;
            }
            JSONObject props = feature.optJSONObject("properties");
            if (props == null) {
                continue;
            }
            String event = optStr(props, "event", "");
            if (!announceable(event)) {
                continue;
            }
            String id = optStr(props, "id", "");
            if (id.isEmpty()) {
                continue;
            }
            String expires = optStr(props, "expires", "");
            String signature = id + "|" + event + "|" + expires;
            observed.add(signature);
            observedIds.add(id);
            if (!voice.categoryEnabled(event)) {
                continue;
            }
            if (!within50Miles(feature.optJSONObject("geometry"), lat, lon)) {
                continue;
            }
            if (!seen.contains(signature)) {
                fresh.add(new Alert(
                        signature,
                        id,
                        event,
                        optStr(props, "areaDesc", ""),
                        expires,
                        optStr(props, "instruction", "")));
            }
        }

        if (!baseline) {
            // The first successful poll establishes the baseline: remember
            // what is already active without alerting on it.
            prefs.edit()
                    .putStringSet("storm_watch_seen", observed)
                    .putBoolean("storm_watch_baseline", true)
                    .apply();
            cancelStaleAlerts(observedIds);
            return;
        }
        if (fresh.isEmpty()) {
            prefs.edit().putStringSet("storm_watch_seen", observed).apply();
            cancelStaleAlerts(observedIds);
            return;
        }
        // Text notifications first: every new alert near you pops up whether
        // or not the app is open and whether or not speech is enabled (the
        // master switch only mutes the voice). Only mark an alert seen after
        // it was actually handed to the notification manager: notify() does
        // not throw when notifications are blocked, and anything over the cap
        // or dropped by a failure must be retried on the next poll.
        fresh.sort(Comparator.comparingInt(alert -> -rank(alert.event)));
        Set<String> delivered = new HashSet<>();
        int posted = 0;
        for (Alert a : fresh) {
            if (posted >= MAX_ALERT_NOTIFS) {
                break;
            }
            if (postAlert(a)) {
                delivered.add(a.signature);
                posted++;
            }
        }
        Set<String> keep = new HashSet<>(observed);
        for (Alert a : fresh) {
            if (!delivered.contains(a.signature)) {
                keep.remove(a.signature);
            }
        }
        prefs.edit().putStringSet("storm_watch_seen", keep).apply();
        cancelStaleAlerts(observedIds);
        if (appForeground) {
            // The app came back while this poll was in flight; its own TTS
            // owns foreground announcements.
            return;
        }
        if (!voice.enabled) {
            return;
        }

        List<Alert> speakable = new ArrayList<>();
        for (Alert a : fresh) {
            if (delivered.contains(a.signature)) {
                speakable.add(a);
            }
        }
        speakable.sort(Comparator.comparingInt(alert -> -rank(alert.event)));
        int spoken = Math.min(MAX_SPOKEN, speakable.size());
        for (int i = 0; i < spoken; i++) {
            speak(announcement(speakable.get(i)));
        }
        if (speakable.size() > MAX_SPOKEN) {
            speak("And " + (speakable.size() - MAX_SPOKEN) + " more new alerts near you.");
        }
    }

    private String fetch(double lat, double lon) throws Exception {
        String point = String.format(Locale.US, "%.4f,%.4f", lat, lon);
        return getJson("https://api.weather.gov/alerts/active?status=actual&point=" + point);
    }

    /** One GET returning the full body; both alerts and weather use it. */
    private String getJson(String spec) throws Exception {
        URL url = new URL(spec);
        HttpURLConnection connection = (HttpURLConnection) url.openConnection();
        connection.setRequestProperty(
                "User-Agent",
                "stormscope/1.5.1 (+https://github.com/photon01666/stormscope)");
        connection.setConnectTimeout(10_000);
        connection.setReadTimeout(15_000);
        try {
            int code = connection.getResponseCode();
            if (code < 200 || code >= 300) {
                throw new IllegalStateException("HTTP " + code);
            }
            try (BufferedReader reader = new BufferedReader(
                    new InputStreamReader(connection.getInputStream(), StandardCharsets.UTF_8))) {
                StringBuilder body = new StringBuilder();
                String line;
                while ((line = reader.readLine()) != null) {
                    body.append(line);
                }
                return body.toString();
            }
        } finally {
            connection.disconnect();
        }
    }

    /** Nearest NWS surface observation text and measurements, cached for five minutes. */
    private String nwsObservation(double lat, double lon) {
        long now = System.currentTimeMillis();
        boolean moved = Double.isNaN(nwsStationLat) || Double.isNaN(nwsStationLon);
        if (!moved) {
            double dLat = (lat - nwsStationLat) * 110.574;
            double dLon = (lon - nwsStationLon) * 111.320 * Math.abs(Math.cos(Math.toRadians(lat)));
            moved = Math.hypot(dLat, dLon) > 8.0;
        }
        if (moved) {
            nwsStationUrl = null;
            nwsCondition = null;
            nwsConditionAt = 0L;
            nwsTemperatureC = Double.NaN;
            nwsWindKmh = Double.NaN;
            nwsWindDirectionDeg = Double.NaN;
            nwsMeasuredAt = 0L;
        }
        if (nwsCondition != null && now - nwsConditionAt < 5 * 60_000L) {
            return nwsCondition;
        }
        try {
            if (nwsStationUrl == null || now - nwsStationAt > 24 * 60 * 60_000L) {
                String pointsUrl = String.format(Locale.US,
                        "https://api.weather.gov/points/%.4f,%.4f", lat, lon);
                JSONObject points = new JSONObject(getJson(pointsUrl));
                JSONObject props = points.optJSONObject("properties");
                String stations = optStr(props, "observationStations", "");
                if (stations.isEmpty()) {
                    return cachedObservation(now);
                }
                JSONArray features = new JSONObject(getJson(stations)).optJSONArray("features");
                if (features == null || features.length() == 0) {
                    return cachedObservation(now);
                }
                JSONObject first = features.optJSONObject(0);
                String id = optStr(first, "id", "");
                if (id.isEmpty()) {
                    return cachedObservation(now);
                }
                if (!id.equals(nwsStationUrl)) {
                    // A moved GPS fix selected another station; never carry
                    // the old station's temperature across.
                    nwsTemperatureC = Double.NaN;
                    nwsWindKmh = Double.NaN;
                    nwsWindDirectionDeg = Double.NaN;
                }
                nwsStationUrl = id;
                nwsStationAt = now;
                nwsStationLat = lat;
                nwsStationLon = lon;
            }
            JSONObject observation = new JSONObject(getJson(nwsStationUrl + "/observations/latest"));
            JSONObject props = observation.optJSONObject("properties");
            if (props != null) {
                nwsTemperatureC = observationValue(props, "temperature");
                nwsWindKmh = observationValue(props, "windSpeed");
                nwsWindDirectionDeg = observationValue(props, "windDirection");
                nwsMeasuredAt = now;
                String icon = optStr(props, "icon", "");
                if (!icon.isEmpty()) {
                    nwsIsDay = !icon.contains("/night/");
                }
                nwsConditionAt = now;
                String text = optStr(props, "textDescription", "").trim();
                if (!text.isEmpty()) {
                    nwsCondition = text;
                    return text;
                }
            }
        } catch (Exception e) {
            Log.w(TAG, "NWS observation fetch failed: " + e);
        }
        return cachedObservation(now);
    }

    /**
     * Cached observation text, or null once it is too old to present as
     * current. Returning the last text forever made a failed refresh look like
     * live weather and suppressed the Open-Meteo fallback.
     */
    private String cachedObservation(long now) {
        return (nwsCondition != null && nwsConditionAt > 0
                && now - nwsConditionAt < OBSERVATION_FRESH_MS) ? nwsCondition : null;
    }

    /** One NWS observation measurement (`{value, unitCode}`), or NaN. */
    private static double observationValue(JSONObject props, String key) {
        JSONObject field = props.optJSONObject(key);
        return field == null ? Double.NaN : field.optDouble("value", Double.NaN);
    }

    /**
     * The forecast panel's on-screen observation, published as a small JSON
     * file. It is only usable for the same point: a pinned point or another
     * radar site must not leak its temperature into this GPS watcher.
     */
    private JSONObject sharedWeather(double lat, double lon) {
        File file = new File(getFilesDir(), "config/stormscope/current-conditions.json");
        if (!file.isFile()) {
            return null;
        }
        long age = System.currentTimeMillis() - file.lastModified();
        if (age < 0 || age > 20 * 60_000L) {
            return null;
        }
        try (BufferedReader reader = new BufferedReader(
                new InputStreamReader(new FileInputStream(file), StandardCharsets.UTF_8))) {
            StringBuilder body = new StringBuilder();
            String line;
            while ((line = reader.readLine()) != null) {
                body.append(line);
            }
            JSONObject json = new JSONObject(body.toString());
            double fileLat = json.optDouble("latitude", Double.NaN);
            double fileLon = json.optDouble("longitude", Double.NaN);
            if (Double.isNaN(fileLat) || Double.isNaN(fileLon)
                    || Math.abs(fileLat - lat) > 0.02
                    || Math.abs(fileLon - lon) > 0.02) {
                return null;
            }
            return json;
        } catch (Exception e) {
            Log.w(TAG, "forecast-panel conditions unavailable: " + e);
            return null;
        }
    }

    /**
     * Current conditions for the persistent notification. The forecast panel
     * publishes the observation it is showing, so the notification reads that
     * exact reading first; when the app is closed or on another point, fall
     * back to the nearest NWS station and finally Open-Meteo.
     */
    private String weatherSummary(double lat, double lon, boolean thunderNearby, boolean wetNearby) {
        String observed;
        double temp = Double.NaN;
        double wind = Double.NaN;
        double dir = Double.NaN;
        int code = -1;
        double precip = 0.0;
        double showers = 0.0;
        boolean isDay = nwsIsDay;

        JSONObject shared = sharedWeather(lat, lon);
        if (shared != null) {
            // Same observation, same timestamp, same units as the forecast
            // panel. No second network race against the NWS API.
            observed = optStr(shared, "text", "").trim();
            double tempC = shared.optDouble("temperature_c", Double.NaN);
            if (!Double.isNaN(tempC)) {
                temp = tempC * 9.0 / 5.0 + 32.0;
            }
            double windKmh = shared.optDouble("wind_speed_kmh", Double.NaN);
            if (!Double.isNaN(windKmh)) {
                wind = windKmh * 0.621371;
            }
            dir = shared.optDouble("wind_direction_deg", Double.NaN);
            isDay = shared.optBoolean("is_day", nwsIsDay);
            Log.d(TAG, "weather from forecast panel: " + observed);
        } else {
            observed = nwsObservation(lat, lon);
            long now = System.currentTimeMillis();
            boolean haveObservation = observed != null && !observed.trim().isEmpty();
            boolean stationFresh = haveObservation
                    && nwsMeasuredAt > 0
                    && now - nwsMeasuredAt < OBSERVATION_FRESH_MS;
            boolean haveStationReading = stationFresh
                    && (!Double.isNaN(nwsTemperatureC) || !Double.isNaN(nwsWindKmh));

            // Open-Meteo is only a fallback when the station has no reading
            // at all. It also supplies a weather code when NWS has no text.
            JSONObject current = null;
            if (!haveStationReading) {
                try {
                    String url = String.format(Locale.US,
                            "https://api.open-meteo.com/v1/forecast"
                                    + "?latitude=%.4f&longitude=%.4f"
                                    + "&current=temperature_2m,weather_code,is_day,wind_speed_10m,"
                                    + "wind_direction_10m,precipitation,rain,showers"
                                    + "&temperature_unit=fahrenheit&wind_speed_unit=mph",
                            lat, lon);
                    current = new JSONObject(getJson(url)).optJSONObject("current");
                } catch (Exception e) {
                    Log.w(TAG, "Open-Meteo fallback failed: " + e);
                }
            }

            temp = current == null
                    ? Double.NaN : current.optDouble("temperature_2m", Double.NaN);
            wind = current == null
                    ? Double.NaN : current.optDouble("wind_speed_10m", Double.NaN);
            dir = current == null
                    ? Double.NaN : current.optDouble("wind_direction_10m", Double.NaN);
            code = current == null ? -1 : current.optInt("weather_code", -1);
            precip = current == null ? 0.0 : current.optDouble("precipitation", 0.0);
            showers = current == null ? 0.0 : current.optDouble("showers", 0.0);

            // Prefer the NWS station measurements, exactly like the forecast,
            // so the notification and the in-app panel cannot disagree. Only
            // a fresh observation may override the fallback.
            if (stationFresh && !Double.isNaN(nwsTemperatureC)) {
                temp = nwsTemperatureC * 9.0 / 5.0 + 32.0;
            }
            if (stationFresh && !Double.isNaN(nwsWindKmh)) {
                wind = nwsWindKmh * 0.621371;
            }
            if (stationFresh && !Double.isNaN(nwsWindDirectionDeg)) {
                dir = nwsWindDirectionDeg;
            }
            isDay = current == null
                    ? nwsIsDay : current.optInt("is_day", 1) != 0;
        }

        boolean haveObservation = observed != null && !observed.trim().isEmpty();
        String word = haveObservation ? observed.trim() : weatherWord(code);
        String lowerWord = word.toLowerCase(Locale.US);
        if (lowerWord.contains("thunder")) {
            word = "Thunderstorms";
            code = 95;
        } else if (lowerWord.contains("snow") || lowerWord.contains("sleet")
                || lowerWord.contains("ice")) {
            code = 71;
        } else if (lowerWord.contains("rain") || lowerWord.contains("shower")
                || lowerWord.contains("drizzle")) {
            code = 61;
        } else if (lowerWord.contains("clear") || lowerWord.contains("fair")
                || lowerWord.contains("sunny")) {
            code = lowerWord.contains("partly") ? 2 : (lowerWord.contains("mostly") ? 1 : 0);
        } else if (lowerWord.contains("partly")) {
            code = 2;
        } else if (lowerWord.contains("cloud") || lowerWord.contains("overcast")) {
            code = 3;
        } else if (lowerWord.contains("fog") || lowerWord.contains("mist")
                || lowerWord.contains("haze") || lowerWord.contains("smoke")) {
            code = 45;
        }
        if (thunderNearby) {
            word = "Thunderstorms";
            code = 95;
        } else if (wetNearby || precip > 0.05) {
            if (word.equals("Overcast") || word.equals("Cloudy") || word.isEmpty()) {
                word = showers > 0.05 ? "Showers" : "Rain";
                code = 61;
            }
        }
        StringBuilder line = new StringBuilder();
        if (!Double.isNaN(temp)) {
            line.append(String.format(Locale.US, "%.0f°F", temp));
        }
        if (!word.isEmpty()) {
            if (line.length() > 0) {
                line.append(" · ");
            }
            line.append(word);
        }
        if (!Double.isNaN(wind) && !Double.isNaN(dir)) {
            // A second line reads better than a long dot-separated run in
            // the notification's larger type.
            if (line.length() > 0) {
                line.append('\n');
            }
            line.append("Wind ").append(compass16(dir))
                    .append(String.format(Locale.US, " %.0f mph", wind));
        }
        if (line.length() == 0) {
            return null;
        }
        lastWeatherCode = code;
        lastIsDay = isDay;
        return line.toString();
    }

    private static String weatherWord(int code) {
        if (code < 0) {
            return "";
        }
        if (code == 0) return "Clear";
        if (code <= 2) return "Mostly clear";
        if (code == 3) return "Overcast";
        if (code <= 48) return "Fog";
        if (code <= 57) return "Drizzle";
        if (code <= 67) return "Rain";
        if (code <= 77) return "Snow";
        if (code <= 82) return "Showers";
        if (code <= 86) return "Snow showers";
        if (code >= 95) return "Thunderstorms";
        return "Cloudy";
    }

    private static String compass16(double degrees) {
        String[] names = {
                "N", "NNE", "NE", "ENE", "E", "ESE", "SE", "SSE",
                "S", "SSW", "SW", "WSW", "W", "WNW", "NW", "NNW"
        };
        int idx = (int) Math.floor((((degrees % 360.0) + 360.0) % 360.0) / 22.5 + 0.5) % 16;
        return names[idx];
    }

    private VoicePrefs readVoicePrefs() {
        VoicePrefs out = new VoicePrefs();
        File file = new File(getFilesDir(),
                "config/stormscope/voice-alerts.json");
        if (!file.isFile()) {
            return out;
        }
        try (FileInputStream in = new FileInputStream(file)) {
            byte[] bytes = new byte[(int) file.length()];
            int read = in.read(bytes);
            if (read <= 0) {
                return out;
            }
            JSONObject json = new JSONObject(new String(bytes, 0, read, StandardCharsets.UTF_8));
            out.enabled = json.optBoolean("enabled", true);
            out.tornado = json.optBoolean("tornado", true);
            out.severeThunderstorm = json.optBoolean("severe_thunderstorm", true);
            out.watches = json.optBoolean("watches", true);
            out.otherWarnings = json.optBoolean("other_warnings", true);
        } catch (Exception e) {
            Log.w(TAG, "Storm Watch cannot read voice settings: " + e);
        }
        return out;
    }

    private static boolean announceable(String event) {
        boolean watchWarningEmergency = event.contains("Warning")
                || event.contains("Watch")
                || event.contains("Emergency");
        // These two winter advisories are actionable even though they are
        // technically advisories (and are commonly zone-based).
        boolean winterAdvisory = event.contains("Winter Weather Advisory")
                || event.contains("Ice Storm Advisory");
        return (watchWarningEmergency || winterAdvisory)
                && !event.contains("Statement");
    }

    private static int rank(String event) {
        if (event.contains("Tornado") && event.contains("Warning")) return 6;
        if (event.contains("Emergency")) return 5;
        if (event.contains("Severe Thunderstorm") && event.contains("Warning")) return 4;
        if (event.contains("Flash Flood") && event.contains("Warning")) return 3;
        if (event.contains("Warning")) return 2;
        return 1;
    }

    private String announcement(Alert alert) {
        StringBuilder text = new StringBuilder("New ").append(alert.event);
        String area = firstAreas(alert.area);
        if (!area.isEmpty()) {
            text.append(" for ").append(area);
        }
        String time = formatTime(alert.expires);
        if (!time.isEmpty()) {
            text.append(". Expires at ").append(time).append('.');
        } else {
            text.append('.');
        }
        String action = action(alert.event, alert.instruction);
        if (action != null) {
            text.append(' ').append(action);
        }
        return text.toString();
    }

    private static String firstAreas(String area) {
        String[] parts = area.split(";");
        StringBuilder out = new StringBuilder();
        int used = 0;
        for (String part : parts) {
            String value = part.trim();
            if (value.isEmpty()) {
                continue;
            }
            if (used == 2) {
                out.append(" and surrounding areas");
                break;
            }
            if (used > 0) {
                out.append(" and ");
            }
            out.append(value);
            used++;
        }
        String text = out.toString();
        return text.length() > 120 ? text.substring(0, 120) : text;
    }

    private String formatTime(String expires) {
        try {
            return OffsetDateTime.parse(expires)
                    .atZoneSameInstant(ZoneId.systemDefault())
                    .format(timeFmt);
        } catch (Exception ignored) {
            return "";
        }
    }

    private static String action(String event, String instruction) {
        if (event.contains("Watch")) {
            return null;
        }
        for (String sentence : instruction.split("[.!?]")) {
            String value = sentence.trim();
            if (!value.isEmpty()) {
                if (value.length() > 160) {
                    value = value.substring(0, 160);
                }
                return value + ".";
            }
        }
        if (event.contains("Tornado")) {
            return "Take cover now.";
        }
        if (event.contains("Severe Thunderstorm")) {
            return "Move indoors now.";
        }
        if (event.contains("Flash Flood")) {
            return "Move to higher ground now.";
        }
        return null;
    }

    // ------------------------------------------------------------------
    // Point-to-warning-polygon distance in the local tangent plane

    private static boolean within50Miles(JSONObject geometry, double lat, double lon) {
        if (geometry == null) {
            // The alerts endpoint was queried with ?point=, so a zone-based
            // alert with no polygon is already known to cover this point.
            // Winter storm watches/warnings are commonly zone-based; treating
            // a missing polygon as "not here" silently dropped them.
            return true;
        }
        String type = optStr(geometry, "type", "");
        JSONArray coordinates = geometry.optJSONArray("coordinates");
        if (coordinates == null) {
            return false;
        }
        if ("Polygon".equals(type)) {
            return ringWithin(coordinates.optJSONArray(0), lat, lon);
        }
        if ("MultiPolygon".equals(type)) {
            for (int i = 0; i < coordinates.length(); i++) {
                JSONArray polygon = coordinates.optJSONArray(i);
                if (polygon != null && ringWithin(polygon.optJSONArray(0), lat, lon)) {
                    return true;
                }
            }
        }
        return false;
    }

    private static boolean ringWithin(JSONArray ring, double lat0, double lon0) {
        if (ring == null || ring.length() < 2) {
            return false;
        }
        int n = ring.length();
        double[] x = new double[n];
        double[] y = new double[n];
        double kmPerLon = 111.320 * Math.abs(Math.cos(Math.toRadians(lat0)));
        double kmPerLat = 110.574;
        for (int i = 0; i < n; i++) {
            JSONArray point = ring.optJSONArray(i);
            if (point == null || point.length() < 2) {
                return false;
            }
            x[i] = (point.optDouble(0) - lon0) * kmPerLon;
            y[i] = (point.optDouble(1) - lat0) * kmPerLat;
        }

        boolean inside = false;
        for (int i = 0, j = n - 1; i < n; j = i++) {
            if (((y[i] > 0) != (y[j] > 0))
                    && (0 < (x[j] - x[i]) * (0 - y[i]) / (y[j] - y[i]) + x[i])) {
                inside = !inside;
            }
        }
        if (inside) {
            return true;
        }

        double best = Double.MAX_VALUE;
        for (int i = 0, j = n - 1; i < n; j = i++) {
            double dx = x[i] - x[j];
            double dy = y[i] - y[j];
            double len2 = dx * dx + dy * dy;
            double t = len2 > 0 ? (-(x[j] * dx + y[j] * dy) / len2) : 0;
            t = Math.max(0, Math.min(1, t));
            double cx = x[j] + t * dx;
            double cy = y[j] + t * dy;
            best = Math.min(best, Math.sqrt(cx * cx + cy * cy));
        }
        return best <= RADIUS_KM;
    }

    private static final class WeatherDisplay {
        final String line;
        final int code;
        final boolean isDay;

        WeatherDisplay(String line, int code, boolean isDay) {
            this.line = line;
            this.code = code;
            this.isDay = isDay;
        }
    }

    private static final class Alert {
        final String signature;
        final String id;
        final String event;
        final String area;
        final String expires;
        final String instruction;

        Alert(String signature, String id, String event, String area, String expires, String instruction) {
            this.signature = signature;
            this.id = id;
            this.event = event;
            this.area = area;
            this.expires = expires;
            this.instruction = instruction;
        }
    }

    private static final class VoicePrefs {
        boolean enabled = true;
        boolean tornado = true;
        boolean severeThunderstorm = true;
        boolean watches = true;
        boolean otherWarnings = true;

        boolean categoryEnabled(String event) {
            if (event.contains("Watch")) return watches;
            if (event.contains("Tornado")) return tornado;
            if (event.contains("Severe Thunderstorm")) return severeThunderstorm;
            return otherWarnings;
        }
    }
}
