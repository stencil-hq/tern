package so.stencil.platform;

import android.app.Activity;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.res.Configuration;
import android.graphics.drawable.Icon;
import android.net.Uri;
import android.os.Build;
import android.service.notification.StatusBarNotification;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.UUID;

/**
 * The app's notifications in the system's shade, for native code's Host::notify
 * (notify.rs), and the permission to post them.
 *
 * A notification is tagged with its id, so a later one with the same id replaces
 * it. Tapping it brings the activity forward with an ACTION_OPEN intent, and so does
 * the button HeadsUp.OPEN; each of its other buttons broadcasts ACTION_BUTTON to
 * NotificationReceiver, which leaves the activity where it is. Android 13 asks the user before the first one shows: what
 * is posted while that question is open waits for the answer.
 *
 * The messaging service posts what a host pushed the same way (postPushed), also
 * in a process the system started only for the message: there is no activity then,
 * so nobody to ask, and no native code, so no buttons.
 *
 * Native code posts from its own thread and the answer arrives on the UI thread,
 * hence the lock.
 */
final class StencilNotifications {
    /** The activity's intent for a tapped notification, named by EXTRA_ID. */
    static final String ACTION_OPEN = "so.stencil.platform.action.NOTIFICATION_OPEN";
    /** The receiver's intent for a pressed button: EXTRA_ACTION of EXTRA_ID. */
    static final String ACTION_BUTTON = "so.stencil.platform.action.NOTIFICATION_BUTTON";
    /** The notification's id (String). */
    static final String EXTRA_ID = "so.stencil.platform.extra.NOTIFICATION_ID";
    /** The pressed button's id (String); for the one that opens the app its post's name for it. */
    static final String EXTRA_ACTION = "so.stencil.platform.extra.NOTIFICATION_ACTION";
    /**
     * requestPermissions' code for PERMISSION (camera.rs asks with 1, storage.rs with 2,
     * StencilActivity's capture with 4).
     */
    static final int PERMISSION_REQUEST = 3;

    private static final String PERMISSION = "android.permission.POST_NOTIFICATIONS";
    // Android 13, which made posting a runtime permission.
    private static final int PERMISSION_SDK = 33;
    // Android 12, which added Notification.Action.Builder.setAuthenticationRequired.
    private static final int AUTHENTICATION_SDK = 31;
    // The extra of a notification that names its button HeadsUp.OPEN (ShownButtons.named).
    private static final String OPENS = "so.stencil.platform.extra.OPENS";
    // The channel of notifications that name none, labeled as the app.
    private static final String DEFAULT_CHANNEL = "default";
    // The app's drawable for the status bar; without one, the app's icon.
    private static final String ICON = "ic_notification";
    // Intents' data scheme. Extras do not tell two PendingIntents apart; the data
    // (the notification's id, the button's as fragment) does.
    private static final String SCHEME = "stencil-notification";
    // The group of silent posts: a group's child stays quiet when only its summary
    // may alert (as androidx's NotificationCompat.Builder.setSilent does it).
    private static final String SILENT_GROUP = "silent";
    /** The flags of every PendingIntent of the app's notifications. */
    static final int PENDING = PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE;
    private static final String[] NO_ACTIONS = new String[0];

    // The permission dialog is open.
    private static boolean asking;
    // The user answered no since the process started.
    private static boolean refused;
    // Posted while asking, by id: shown once the user allows them.
    private static final Map<String, Notification> waiting = new LinkedHashMap<>();
    // The buttons of what this process posted last under each id.
    private static final ShownButtons shown = new ShownButtons();

    private StencilNotifications() {}

    /**
     * Posts a notification, replacing the one with the same {@code id}: whether it
     * shows, or will once the user answers the permission dialog this opens (the
     * first post on Android 13+, with the activity in front). False when the user
     * turned the app's notifications off.
     *
     * {@code subtitle} (null for none) is the sub text beside the app's name and
     * {@code body} expands. Button i is {@code actionLabels[i]}, reported as
     * {@code actionIds[i]}, and with {@code actionUnlock[i]} asks for the device to
     * be unlocked first (Android 12+); with one of those, the buttons show only where
     * a heads-up shows all of {@code title}, {@code body} and its label, if need be without
     * the one that opens the app (HeadsUp). {@code silent} posts without sound, vibration or a
     * heads-up. The channel {@code channelId} is created when new,
     * named {@code channelName} and interrupting when {@code urgent}; a null one is
     * the default channel, named after the app.
     */
    static synchronized boolean post(Activity activity, String id, String title, String subtitle,
            String body, String[] actionIds, String[] actionLabels, boolean[] actionUnlock,
            boolean silent, String channelId, String channelName, boolean urgent) {
        NotificationManager manager = activity.getSystemService(NotificationManager.class);
        CharSequence name = channelName;
        if (channelId == null) {
            channelId = DEFAULT_CHANNEL;
            name = activity.getApplicationInfo().loadLabel(activity.getPackageManager());
            urgent = false;
        }
        // The system keeps an existing channel as the user set it up.
        manager.createNotificationChannel(channel(channelId, name, urgent));
        String[] names = ShownButtons.named(actionIds, UUID.randomUUID().toString());
        Notification notification = build(activity, id, title, subtitle, body, actionIds, names,
                actionLabels, actionUnlock, silent, channelId);

        waiting.remove(id);
        shown.posted(id, names);
        if (manager.areNotificationsEnabled()) {
            manager.notify(id, 0, notification);
            return true;
        }
        if (!ask(activity)) {
            return false;
        }
        waiting.put(id, notification);
        return true;
    }

    /**
     * Posts what a host pushed, replacing the notification with the same {@code id}:
     * whether it shows. False while the app may not post, as only an activity can
     * ask the user. {@code subtitle}, {@code body} and {@code urgent} are post's.
     *
     * The fixed FCM channels use their current resource labels. Re-registering
     * them updates their display text after a locale change, not user settings.
     */
    static synchronized boolean postPushed(Context context, String id, String title,
            String subtitle, String body, String channelId, String channelName,
            String description, boolean urgent) {
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        if (!manager.areNotificationsEnabled()) {
            return false;
        }
        NotificationChannel channel = channel(channelId, channelName, urgent);
        channel.setDescription(description);
        manager.createNotificationChannel(channel);
        waiting.remove(id);
        shown.posted(id, NO_ACTIONS);
        manager.notify(id, 0, build(context, id, title, subtitle, body, NO_ACTIONS, NO_ACTIONS,
                NO_ACTIONS, new boolean[0], false, channelId));
        return true;
    }

    private static NotificationChannel channel(String id, CharSequence name, boolean urgent) {
        return new NotificationChannel(id, name, urgent
                ? NotificationManager.IMPORTANCE_HIGH : NotificationManager.IMPORTANCE_DEFAULT);
    }

    /**
     * The notification {@code id} for the channel {@code channelId}, as post
     * describes it, its buttons told apart by {@code names} (ShownButtons). A tap opens StencilActivity, started when the process has none.
     */
    private static Notification build(Context context, String id, String title, String subtitle,
            String body, String[] actionIds, String[] names, String[] actionLabels,
            boolean[] actionUnlock, boolean silent, String channelId) {
        Intent tap = new Intent(ACTION_OPEN, identity(id, null), context, StencilActivity.class)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                .putExtra(EXTRA_ID, id);
        PendingIntent open = PendingIntent.getActivity(context, 0, tap, PENDING);
        Notification.Builder builder = new Notification.Builder(context, channelId)
                .setSmallIcon(icon(context))
                .setContentTitle(title)
                .setContentText(body)
                .setStyle(new Notification.BigTextStyle().bigText(body))
                .setShowWhen(true)
                .setAutoCancel(true)
                .setContentIntent(open);
        if (subtitle != null) {
            builder.setSubText(subtitle);
        }
        if (silent) {
            builder.setGroup(SILENT_GROUP).setGroupAlertBehavior(Notification.GROUP_ALERT_SUMMARY);
        }
        Configuration device = context.getResources().getConfiguration();
        int buttons = HeadsUp.count(actionIds, actionUnlock, actionLabels, title, body,
                device.fontScale, device.screenWidthDp);
        for (int i = 0; i < buttons; i++) {
            boolean opens = HeadsUp.OPEN.equals(actionIds[i]);
            Intent press = new Intent(opens ? ACTION_OPEN : ACTION_BUTTON, identity(id, names[i]),
                    context, opens ? StencilActivity.class : NotificationReceiver.class)
                    .putExtra(EXTRA_ID, id)
                    .putExtra(EXTRA_ACTION, names[i]);
            if (opens) {
                press.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                builder.getExtras().putString(OPENS, names[i]);
            }
            Notification.Action.Builder action = new Notification.Action.Builder((Icon) null,
                    actionLabels[i], opens ? PendingIntent.getActivity(context, 0, press, PENDING)
                            : PendingIntent.getBroadcast(context, 0, press, PENDING));
            if (actionUnlock[i] && Build.VERSION.SDK_INT >= AUTHENTICATION_SDK) {
                action.setAuthenticationRequired(true);
            }
            builder.addAction(action.build());
        }
        return builder.build();
    }

    /** Takes the notification {@code id} out of the shade, or out of those waiting. */
    static synchronized void remove(Context context, String id) {
        waiting.remove(id);
        shown.removed(id);
        context.getSystemService(NotificationManager.class).cancel(id, 0);
    }

    /**
     * Takes the notification {@code id} out of the shade once its button {@code action}
     * was pressed; not when another post took its place since, or an earlier process
     * posted it.
     */
    static synchronized void pressed(Context context, String id, String action) {
        if (shown.has(id, action)) {
            remove(context, id);
        }
    }

    /**
     * Takes the notification {@code id} out of the shade once its button {@code name} that
     * opens the app was pressed, also one an earlier process posted; not when another post
     * took its place since.
     */
    static synchronized void opened(Context context, String id, String name) {
        if (shown.knows(id)) {
            pressed(context, id, name);
            return;
        }
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        for (StatusBarNotification posted : manager.getActiveNotifications()) {
            if (id.equals(posted.getTag())
                    && name.equals(posted.getNotification().extras.getString(OPENS))) {
                manager.cancel(id, 0);
            }
        }
    }

    /** Asks the user to allow notifications ahead of the first one, unless answered. */
    static synchronized void request(Activity activity) {
        if (!activity.getSystemService(NotificationManager.class).areNotificationsEnabled()) {
            ask(activity);
        }
    }

    /**
     * The answer to PERMISSION_REQUEST (UI thread): what waited shows when the user
     * allowed it and is dropped otherwise. No results at all is a dialog the system
     * took away, not a refusal.
     */
    static synchronized void answered(Context context, int[] results) {
        boolean granted = results.length > 0 && results[0] == PackageManager.PERMISSION_GRANTED;
        asking = false;
        refused = results.length > 0 && !granted;
        if (granted) {
            NotificationManager manager = context.getSystemService(NotificationManager.class);
            for (Map.Entry<String, Notification> entry : waiting.entrySet()) {
                manager.notify(entry.getKey(), 0, entry.getValue());
            }
        }
        waiting.clear();
    }

    /**
     * Whether an answer is on its way: opens the permission dialog unless it is
     * open. Not on Android 12 and older, which have none; not once the user
     * refused (in this process, or once before it: the system then wants a
     * rationale first); not while the activity is out of focus, where the system
     * would show no dialog.
     */
    private static boolean ask(Activity activity) {
        if (asking) {
            return true;
        }
        if (Build.VERSION.SDK_INT < PERMISSION_SDK || refused || !activity.hasWindowFocus()
                || activity.shouldShowRequestPermissionRationale(PERMISSION)) {
            return false;
        }
        asking = true;
        activity.runOnUiThread(() ->
                activity.requestPermissions(new String[] {PERMISSION}, PERMISSION_REQUEST));
        return true;
    }

    /**
     * The data that tells the intent of the notification {@code id}, or of its
     * button {@code action}, from every other one.
     */
    static Uri identity(String id, String action) {
        return Uri.fromParts(SCHEME, id, action);
    }

    /** The status bar icon of the app's notifications. */
    static int icon(Context context) {
        int icon = context.getResources().getIdentifier(ICON, "drawable", context.getPackageName());
        return icon != 0 ? icon : context.getApplicationInfo().icon;
    }
}
