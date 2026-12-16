package io.github.rippelz.rustudio;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.Build;
import android.os.IBinder;
import android.util.Log;

/**
 * Low-priority Foreground Service that keeps Rustudio's process out of Android's
 * Cached App Freezer and protects active editor sessions, unsaved place state,
 * and Team Create connections from aggressive background OOM kills when the user
 * switches to another app (Discord, browser, Files, etc.).
 *
 * Automatically stops when the user swipes Rustudio from Recents
 * (`onTaskRemoved` + `android:stopWithTask="true"`), taps the notification's
 * Stop action, or closes the Activity cleanly.
 */
public class KeepAliveService extends Service {
    private static final String TAG = "RustudioKeepAlive";
    private static final String CHANNEL_ID = "rustudio_session_keepalive";
    private static final int NOTIF_ID = 41010;
    public static final String ACTION_STOP = "io.github.rippelz.rustudio.ACTION_STOP_KEEPALIVE";

    private static volatile boolean running = false;

    public static boolean isRunning() {
        return running;
    }

    @Override
    public void onCreate() {
        super.onCreate();
        ensureChannel();
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent != null && ACTION_STOP.equals(intent.getAction())) {
            stopAndCleanup();
            return START_NOT_STICKY;
        }
        try {
            Notification notif = buildNotification();
            if (Build.VERSION.SDK_INT >= 34) {
                startForeground(
                    NOTIF_ID,
                    notif,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
                );
            } else {
                startForeground(NOTIF_ID, notif);
            }
            running = true;
        } catch (Throwable t) {
            Log.w(TAG, "startForeground failed; continuing without FGS keep-alive", t);
            running = false;
            stopSelf();
        }
        return START_NOT_STICKY;
    }

    @Override
    public void onTaskRemoved(Intent rootIntent) {
        super.onTaskRemoved(rootIntent);
        stopAndCleanup();
        // User swiped Rustudio away from Recents: terminate the process cleanly
        // so reopening never attaches to a winit/NativeActivity stuck in
        // onDestroy() (which would render a permanent black screen).
        android.os.Process.killProcess(android.os.Process.myPid());
        System.exit(0);
    }

    @Override
    public void onDestroy() {
        running = false;
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    private void stopAndCleanup() {
        running = false;
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                stopForeground(STOP_FOREGROUND_REMOVE);
            } else {
                @SuppressWarnings("deprecation")
                boolean remove = true;
                stopForeground(remove);
            }
        } catch (Throwable ignored) {
        }
        stopSelf();
    }

    private void ensureChannel() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) {
            return;
        }
        NotificationManager nm = (NotificationManager) getSystemService(NOTIFICATION_SERVICE);
        if (nm == null) {
            return;
        }
        NotificationChannel ch = new NotificationChannel(
            CHANNEL_ID,
            "Active Editor Session",
            NotificationManager.IMPORTANCE_LOW
        );
        ch.setDescription("Keeps Rustudio alive in the background while you switch apps.");
        ch.setShowBadge(false);
        ch.setSound(null, null);
        ch.enableVibration(false);
        ch.enableLights(false);
        nm.createNotificationChannel(ch);
    }

    private Notification buildNotification() {
        Intent resumeIntent = new Intent(this, RustudioActivity.class);
        resumeIntent.addFlags(
            Intent.FLAG_ACTIVITY_SINGLE_TOP
                | Intent.FLAG_ACTIVITY_CLEAR_TOP
                | Intent.FLAG_ACTIVITY_REORDER_TO_FRONT
        );
        int piFlags = PendingIntent.FLAG_UPDATE_CURRENT;
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
            piFlags |= PendingIntent.FLAG_IMMUTABLE;
        }
        PendingIntent resumePi = PendingIntent.getActivity(this, 1, resumeIntent, piFlags);

        Intent stopIntent = new Intent(this, KeepAliveService.class);
        stopIntent.setAction(ACTION_STOP);
        PendingIntent stopPi = PendingIntent.getService(this, 2, stopIntent, piFlags);

        Notification.Builder b = (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O)
            ? new Notification.Builder(this, CHANNEL_ID)
            : new Notification.Builder(this);

        int icon = getApplicationInfo().icon;
        if (icon != 0) {
            b.setSmallIcon(icon);
        }
        b.setContentTitle("Rustudio session active")
            .setContentText("Keeping your project alive in the background. Tap to return.")
            .setContentIntent(resumePi)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setCategory(Notification.CATEGORY_SERVICE);

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            b.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_DEFERRED);
        }

        Notification.Action stopAction = new Notification.Action.Builder(
            null,
            "Pause Keep-Alive",
            stopPi
        ).build();
        b.addAction(stopAction);

        return b.build();
    }
}
