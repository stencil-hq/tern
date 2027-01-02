package so.stencil.platform;

import android.app.Activity;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.pm.ServiceInfo;
import android.os.Build;
import android.os.IBinder;
import android.util.Log;

/**
 * Keeps a voice call of native code's (voice.rs) going while the app is off the
 * screen: a foreground service of the microphone's type, which the system lets start
 * only from the visible activity, and the system's audio set up for a conversation
 * (VoiceRoute). Its notification has no buttons: the program that asked for the call
 * mutes and ends it.
 *
 * One call at a time, each with an id of its own. Its listener hears STARTED once
 * native code may open the microphone, or why it may not; and when the call must end,
 * GONE as the service is taken or SILENCED as the microphone is: native code then closes
 * its devices and stops the call here, as at any other end. The system never restarts
 * the service (START_NOT_STICKY): no call is left by then.
 *
 * Native code starts and stops calls from its own threads, everything else runs on
 * the UI thread, hence the lock.
 */
public final class VoiceService extends Service {
    /** Hears what becomes of a call. */
    interface Listener {
        void voice(long call, int state);
    }

    // What a listener hears (voice.rs).
    static final int STARTED = 0;
    static final int DENIED = 1;
    static final int HIDDEN = 2;
    static final int FAILED = 3;
    static final int GONE = 4;
    static final int SILENCED = 5;

    /**
     * requestPermissions' code for PERMISSION (camera.rs asks with 1, storage.rs with 2,
     * StencilNotifications with 3, StencilActivity's capture with 4).
     */
    static final int PERMISSION_REQUEST = 5;

    private static final String PERMISSION = "android.permission.RECORD_AUDIO";
    private static final String TAG = "stencil";
    private static final String CHANNEL = "voice";
    // The service's intent carries the id of the call it was sent for.
    private static final String EXTRA_CALL = "so.stencil.platform.extra.VOICE_CALL";
    // The foreground notification's id: it has no tag, unlike the app's others.
    private static final int NOTIFICATION = 1;
    // How long until a question the system did not put to the user is asked again.
    private static final long ASK_AGAIN_MS = 500;

    // The call native code started last and did not stop yet (0: none), who hears of it,
    // and what its microphone records (VoiceRoute).
    private static long call;
    private static Listener listener;
    private static int sampleRate;
    private static int encoding;
    // The instance in the foreground for it.
    private static VoiceService running;
    // The user has yet to answer PERMISSION_REQUEST, maybe a call's given up meanwhile.
    private static boolean asking;

    private VoiceRoute route;

    /**
     * Starts call {@code id} from {@code activity}, asking the user for the microphone
     * first unless the app has it. Native code will record mono at {@code rate} in
     * {@code format}, one of AudioFormat's encodings.
     */
    static synchronized void start(Activity activity, long id, int rate, int format,
            Listener hears) {
        call = id;
        listener = hears;
        sampleRate = rate;
        encoding = format;
        activity.runOnUiThread(() -> ask(activity, id));
    }

    private static synchronized void ask(Activity activity, long id) {
        if (call != id) {
            return;
        }
        if (allowed(activity)) {
            launch(activity);
        } else if (!visible(activity)) {
            tell(HIDDEN);
        } else if (!asking) {
            asking = true;
            activity.requestPermissions(new String[] {PERMISSION}, PERMISSION_REQUEST);
        }
    }

    /**
     * The answer to PERMISSION_REQUEST (UI thread), for the call that is on: one given
     * up meanwhile leaves its question, or the permission, to the next. A refusal is
     * the next's as well: the question is the app's, not one call's, and asked again at
     * once it would nag the user, whose second refusal the system keeps for good.
     */
    static synchronized void answered(Activity activity, int[] results) {
        asking = false;
        if (call == 0 || running != null) {
            return;
        }
        if (allowed(activity)) {
            launch(activity);
        } else if (results.length == 0) {
            // Not the user's: another of the app's questions is open, or the system
            // took this one away.
            long id = call;
            activity.getWindow().getDecorView().postDelayed(
                    () -> ask(activity, id), ASK_AGAIN_MS);
        } else {
            tell(DENIED);
        }
    }

    private static boolean visible(Activity activity) {
        return activity.getWindow().getDecorView().isShown();
    }

    private static boolean allowed(Context context) {
        return context.checkSelfPermission(PERMISSION) == PackageManager.PERMISSION_GRANTED;
    }

    private static void launch(Activity activity) {
        // Out of sight the system would refuse the service, or run it with a silent
        // microphone.
        if (!visible(activity)) {
            tell(HIDDEN);
            return;
        }
        try {
            activity.startService(
                    new Intent(activity, VoiceService.class).putExtra(EXTRA_CALL, call));
        } catch (IllegalStateException | SecurityException e) {
            Log.w(TAG, "cannot start the voice service", e);
            tell(FAILED);
        }
    }

    /**
     * Stops call {@code id}, whose devices are closed: the service leaves the
     * foreground and the system's audio is as before, on return.
     */
    static synchronized void stop(long id) {
        if (call != id) {
            return;
        }
        call = 0;
        listener = null;
        VoiceService stopped = running;
        running = null;
        if (stopped != null) {
            stopped.route.close();
            stopped.stopForeground(STOP_FOREGROUND_REMOVE);
            stopped.stopSelf();
        }
    }

    /** The call, if any, must end: its listener stops it once its devices are closed. */
    static synchronized void gone() {
        if (call != 0) {
            tell(GONE);
        }
    }

    /** The running call, if any, must end: the system silences its microphone. */
    static synchronized void silenced() {
        if (running != null) {
            tell(SILENCED);
        }
    }

    private static void tell(int state) {
        listener.voice(call, state);
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        synchronized (VoiceService.class) {
            // Not for a call given up on the way here: the one on now may not start yet.
            if (intent.getLongExtra(EXTRA_CALL, -1) == call && running == null) {
                try {
                    foreground();
                    route = new VoiceRoute(this, sampleRate, encoding);
                    running = this;
                    tell(STARTED);
                } catch (RuntimeException e) {
                    Log.w(TAG, "cannot keep the voice call in the foreground", e);
                    tell(FAILED);
                }
            }
            // No call came of it. Only this start ends, as a newer call's may follow it.
            if (running != this) {
                stopSelf(startId);
            }
        }
        return START_NOT_STICKY;
    }

    private void foreground() {
        String title = getString(R.string.voice_title);
        getSystemService(NotificationManager.class).createNotificationChannel(
                new NotificationChannel(CHANNEL, title, NotificationManager.IMPORTANCE_LOW));
        Intent open = new Intent(this, StencilActivity.class)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        Notification.Builder builder = new Notification.Builder(this, CHANNEL)
                .setSmallIcon(StencilNotifications.icon(this))
                .setContentTitle(title)
                .setContentText(getString(R.string.voice_text))
                .setCategory(Notification.CATEGORY_SERVICE)
                // Nothing in it is private, and a locked phone's microphone is on too.
                .setVisibility(Notification.VISIBILITY_PUBLIC)
                .setOngoing(true)
                .setContentIntent(
                        PendingIntent.getActivity(this, 0, open, StencilNotifications.PENDING));
        if (Build.VERSION.SDK_INT >= 31) {
            // Android 12 may hold a service's notification back for seconds otherwise.
            builder.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE);
        }
        // Android 11 named the microphone's type.
        if (Build.VERSION.SDK_INT >= 30) {
            startForeground(NOTIFICATION, builder.build(),
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE);
        } else {
            startForeground(NOTIFICATION, builder.build());
        }
    }

    /** The user swiped the app out of Recents. */
    @Override
    public void onTaskRemoved(Intent rootIntent) {
        gone();
    }

    @Override
    public void onDestroy() {
        // Under the lock, as stop may be on its way through on another thread.
        synchronized (VoiceService.class) {
            if (running == this) {
                // The system took it.
                gone();
            }
        }
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
