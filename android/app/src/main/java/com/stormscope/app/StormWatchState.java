package com.stormscope.app;

import android.content.Context;
import android.os.SystemClock;
import android.util.Log;

import java.io.BufferedReader;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;

/**
 * The only state the UI process has to hand to Storm Watch.
 *
 * Storm Watch runs in a separate {@code :watch} process (see the service's
 * {@code android:process} attribute) so that tearing down the GameActivity and
 * its native event loop can never ANR the watcher. SharedPreferences is not
 * safe to share between processes -- every process caches its own copy -- so
 * the latest GPS fix and the app-foreground flag travel through this tiny
 * file. The UI process writes it atomically; the service reads it on each
 * poll.
 */
final class StormWatchState {
    private static final String TAG = "stormscope";
    private static final String DIR = "config/stormscope";
    private static final String FILE = "storm-watch-state.txt";

    final double lat;
    final double lon;
    final boolean foreground;
    /** Monotonic (elapsedRealtime) timestamp of the last write. */
    final long writtenAtMs;

    private StormWatchState(double lat, double lon, boolean foreground, long writtenAtMs) {
        this.lat = lat;
        this.lon = lon;
        this.foreground = foreground;
        this.writtenAtMs = writtenAtMs;
    }

    /**
     * UI process: publish the latest fix and whether the app is visible.
     * A null/NaN location keeps the previous fix so a foreground-only update
     * (onResume/onPause before the first GPS fix) cannot erase the point the
     * watcher is polling.
     */
    static synchronized void write(Context context, double[] location, boolean foreground) {
        if (context == null) {
            return;
        }
        double lat = location == null ? Double.NaN : location[0];
        double lon = location == null ? Double.NaN : location[1];
        if (Double.isNaN(lat) || Double.isNaN(lon)) {
            Snapshot previous = read(context);
            lat = previous.lat;
            lon = previous.lon;
        }
        File dir = new File(context.getFilesDir(), DIR);
        if (!dir.isDirectory() && !dir.mkdirs()) {
            Log.w(TAG, "Storm Watch state directory unavailable");
            return;
        }
        File target = new File(dir, FILE);
        File temp = new File(dir, FILE + ".tmp");
        String body = Double.toString(lat) + "\n"
                + Double.toString(lon) + "\n"
                + (foreground ? "1" : "0") + "\n"
                + SystemClock.elapsedRealtime() + "\n";
        try (FileOutputStream out = new FileOutputStream(temp)) {
            out.write(body.getBytes(StandardCharsets.US_ASCII));
        } catch (IOException e) {
            Log.w(TAG, "Storm Watch state write failed: " + e);
            return;
        }
        if (!temp.renameTo(target)) {
            // Internal storage renames atomically, but never leave the watcher
            // with no state if the filesystem refuses.
            target.delete();
            if (!temp.renameTo(target)) {
                try (FileOutputStream out = new FileOutputStream(target)) {
                    out.write(body.getBytes(StandardCharsets.US_ASCII));
                } catch (IOException e) {
                    Log.w(TAG, "Storm Watch state fallback write failed: " + e);
                }
            }
        }
    }

    /** Service process: the last fix and foreground flag, or NaNs/false. */
    static Snapshot read(Context context) {
        File file = new File(new File(context.getFilesDir(), DIR), FILE);
        if (!file.isFile()) {
            return new Snapshot(Double.NaN, Double.NaN, false, 0L);
        }
        try (BufferedReader reader = new BufferedReader(new InputStreamReader(
                new FileInputStream(file), StandardCharsets.US_ASCII))) {
            String lat = reader.readLine();
            String lon = reader.readLine();
            String foreground = reader.readLine();
            String writtenAt = reader.readLine();
            return new Snapshot(
                    lat == null ? Double.NaN : Double.parseDouble(lat),
                    lon == null ? Double.NaN : Double.parseDouble(lon),
                    "1".equals(foreground),
                    writtenAt == null ? 0L : Long.parseLong(writtenAt));
        } catch (Exception e) {
            Log.w(TAG, "Storm Watch state read failed: " + e);
            return new Snapshot(Double.NaN, Double.NaN, false, 0L);
        }
    }

    static final class Snapshot {
        final double lat;
        final double lon;
        final boolean foreground;
        final long writtenAtMs;

        Snapshot(double lat, double lon, boolean foreground, long writtenAtMs) {
            this.lat = lat;
            this.lon = lon;
            this.foreground = foreground;
            this.writtenAtMs = writtenAtMs;
        }
    }
}
