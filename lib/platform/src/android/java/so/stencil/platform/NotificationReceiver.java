package so.stencil.platform;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.util.Log;

/**
 * Hears the buttons of the app's notifications (StencilNotifications.ACTION_BUTTON),
 * so that pressing one answers the notification without bringing the activity
 * forward.
 *
 * The press goes to native code, which runs only under the activity. When the
 * system ended the process since the notification was posted, the broadcast
 * starts a process with no activity and no native code in it: the press is
 * dropped and the notification stays, so tapping it still opens the app. It also
 * stays when a newer post took the pressed one's place.
 */
public final class NotificationReceiver extends BroadcastReceiver {
    private static final String TAG = "stencil";

    @Override
    public void onReceive(Context context, Intent intent) {
        if (!StencilNotifications.ACTION_BUTTON.equals(intent.getAction())) {
            return;
        }
        String id = intent.getStringExtra(StencilNotifications.EXTRA_ID);
        String action = intent.getStringExtra(StencilNotifications.EXTRA_ACTION);
        if (id == null || action == null) {
            return;
        }
        if (!StencilActivity.hearsButtons()) {
            Log.i(TAG, "notification button dropped: native code is not running");
            return;
        }
        // A button, unlike a tap on the notification, leaves it in the shade. It goes
        // before native code hears the press, which may post under its id again.
        StencilNotifications.pressed(context, id, action);
        StencilActivity.notificationButton(id, action);
    }
}
