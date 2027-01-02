package so.stencil.platform;

import android.accessibilityservice.AccessibilityService;
import android.accessibilityservice.AccessibilityServiceInfo;
import android.app.Activity;
import android.app.Instrumentation;
import android.app.Notification;
import android.app.NotificationManager;
import android.app.Service;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageManager;
import android.content.pm.ServiceInfo;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioRecord;
import android.media.AudioRecordingConfiguration;
import android.media.MediaRecorder;
import android.os.Build;
import android.os.Bundle;
import android.os.ConditionVariable;
import android.os.Handler;
import android.os.Looper;
import android.os.ParcelFileDescriptor;
import android.os.SystemClock;
import android.service.notification.StatusBarNotification;
import android.util.Log;
import android.view.View;
import android.view.accessibility.AccessibilityNodeInfo;
import java.io.InputStream;
import java.lang.reflect.Field;
import java.util.List;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.FutureTask;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;

/**
 * Device regression for a voice call's service (tools/android/test-voice.sh), run
 * inside the installed app on its real activity, with this class as the call's
 * listener in native code's place, and a recording of its own in the call's.
 *
 * No step reads a word of the emulator's language, or waits for the system on the app's
 * main thread: Android ends the run of a test whose app leaves a change of focus alone,
 * after five seconds if the app just left the screen. What must come is waited for,
 * SLOW_MS at most, and judged once it came. What must not come is looked for once
 * whatever would bring it has come, or, where only the system knows when that is,
 * watched for WATCHED_MS: a slow system can hide a defect there, and never fail a call
 * that did right.
 */
public final class VoiceServiceTest extends Instrumentation {
    // No id native code, which counts from one, gets to.
    private static final long CALL = 1L << 40;
    // How long what must come may take: far longer than a slow emulator needs.
    private static final long SLOW_MS = 120_000;
    // How long a call is watched for what it must not hear.
    private static final long WATCHED_MS = 2_000;

    // What the call's microphone records.
    private static final int SAMPLE_RATE = 48_000;
    private static final int ENCODING = AudioFormat.ENCODING_PCM_FLOAT;

    private static final String CAMERA = "android.permission.CAMERA";
    private static final String MICROPHONE = "android.permission.RECORD_AUDIO";
    // What an activity asks the system's permission question with (PackageManager's
    // ACTION_REQUEST_PERMISSIONS).
    private static final String QUESTION = "android.content.pm.action.REQUEST_PERMISSIONS";
    // That question's buttons, by their ids: its words are the emulator's language's.
    private static final String BUTTON = "com.android.permissioncontroller:id/permission_";
    private static final String ALLOW = BUTTON + "allow_foreground_only_button";
    private static final String REFUSE = BUTTON + "deny_button";

    private final BlockingQueue<Integer> heard = new LinkedBlockingQueue<>();
    private final BlockingQueue<Activity> resumed = new LinkedBlockingQueue<>();
    private boolean denied;
    private AudioManager audio;
    // The app's conversation while a call's audio mode is looked at (inCall).
    private AudioRecord talking;

    @Override
    public void onCreate(Bundle arguments) {
        super.onCreate(arguments);
        denied = arguments.containsKey("denied");
        start();
    }

    @Override
    public void callActivityOnResume(Activity activity) {
        super.callActivityOnResume(activity);
        resumed.add(activity);
    }

    @Override
    public void onStart() {
        Bundle result = new Bundle();
        try {
            audio = getTargetContext().getSystemService(AudioManager.class);
            getTargetContext().startActivity(new Intent(getTargetContext(), StencilActivity.class)
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
            Activity activity = resumed.poll(SLOW_MS, TimeUnit.MILLISECONDS);
            check(activity != null, "the app did not start");
            // An emulator's graphics sometimes hang for good before the app's first frame,
            // and its UI thread with them at the next pause: calls would hear nothing.
            Field presented = field(StencilActivity.class, "presented");
            until("the app drew no frame", () -> presented.getBoolean(activity));
            comesToRest(activity);
            if (denied) {
                refuses(activity);
            } else {
                startsOnlyItsOwnCall(activity);
                showsOnALockedPhone(activity);
                givesTheRestBack(activity);
                keepsTheCall(activity);
                if (Build.VERSION.SDK_INT >= 31) {
                    // Last, as no Home may follow them: some time after a recording began
                    // under the blocked microphone, the system asks to allow it, in the app's
                    // task, which it takes back to the front for that.
                    front(activity);
                    endsSilenced(activity, true);
                    endsSilenced(activity, false);
                    looksAgain(activity);
                }
            }
            result.putString(REPORT_KEY_STREAMRESULT, "passed");
        } catch (Exception | AssertionError failure) {
            result.putString(REPORT_KEY_STREAMRESULT,
                    "FAILED: " + Log.getStackTraceString(failure));
        }
        finish(Activity.RESULT_OK, result);
    }

    /**
     * Waits until the app's native thread is through its first frames: software graphics
     * draw the first for seconds after it was presented, and the thread waits for them.
     * The main thread waits for that one whenever the activity pauses, so a Home before
     * could end the run, and when it saves its state, which it is asked to do here.
     */
    private void comesToRest(Activity activity) throws Exception {
        long[] busy = {SystemClock.uptimeMillis()};
        until("the app's native thread stays busy", () -> {
            long asked = SystemClock.uptimeMillis();
            onMain(() -> callActivityOnSaveInstanceState(activity, new Bundle()));
            long answered = SystemClock.uptimeMillis();
            if (answered - asked > 500) {
                busy[0] = answered;
            }
            return answered - busy[0] > WATCHED_MS;
        });
    }

    private void refuses(Activity activity) throws Exception {
        begin(activity, CALL, VoiceService.DENIED);
        unheard("after its refusal");
        check(audio.getMode() == AudioManager.MODE_NORMAL, "a refused call changed the audio mode");
        VoiceService.stop(CALL);

        home(activity);
        begin(activity, CALL + 1, VoiceService.HIDDEN);
        VoiceService.stop(CALL + 1);

        shell("pm clear-permission-flags " + getTargetContext().getPackageName() + " "
                + MICROPHONE + " user-set user-fixed");
        front(activity);
        asksOnce(activity);
    }

    /**
     * A call waits for a question that is open, another feature's or a given up call's,
     * and takes that one's answer for its own, a refusal too: the app asks once for each
     * answer of the user's. The questions are told apart by the order the app asked them
     * in and by what the app is allowed once they are answered.
     */
    private void asksOnce(Activity activity) throws Exception {
        AccessibilityServiceInfo info = getUiAutomation().getServiceInfo();
        info.flags |= AccessibilityServiceInfo.FLAG_REPORT_VIEW_IDS;
        getUiAutomation().setServiceInfo(info);
        // Counts the questions the app puts to the system, which takes one at a time
        // from an activity.
        ActivityMonitor asked = addMonitor(new IntentFilter(QUESTION), null, false);

        // Another feature's question: a call that starts under it is not refused.
        activity.runOnUiThread(() -> activity.requestPermissions(new String[] {CAMERA}, 99));
        AccessibilityNodeInfo camera = question(asked, 1, null);
        start(activity, CALL + 2);
        unheard("before the camera's answer");
        answer(camera, ALLOW);
        until("the first question did not allow the camera", () -> allowed(CAMERA));
        check(!allowed(MICROPHONE), "the camera's question allowed the microphone");

        // The call's own comes next. Given up under it, the call leaves it to the next
        // one, and its refusal with it.
        AccessibilityNodeInfo microphone = question(asked, 2, camera);
        VoiceService.stop(CALL + 2);
        start(activity, CALL + 3);
        unheard("before its question's answer");
        answer(microphone, REFUSE);
        hears(VoiceService.DENIED);
        // A question the system did not put to the user is asked again after this long:
        // one the service put off for this call has come by now.
        passes(field(VoiceService.class, "ASK_AGAIN_MS").getLong(null));
        Integer more = heard.poll();
        check(more == null && asked.getHits() == 2, "after a refusal the app had asked "
                + asked.getHits() + " times, not 2, and its call heard " + more);
        check(!allowed(MICROPHONE), "a refusal allowed the microphone");
        VoiceService.stop(CALL + 3);

        // A later call asks again. Given up as well, it leaves the permission to the next.
        start(activity, CALL + 4);
        AccessibilityNodeInfo again = question(asked, 3, microphone);
        VoiceService.stop(CALL + 4);
        start(activity, CALL + 5);
        unheard("before its question's answer");
        answer(again, ALLOW);
        hears(VoiceService.STARTED);
        check(allowed(MICROPHONE), "a call started without the microphone");
        inCall();
        passes(field(VoiceService.class, "ASK_AGAIN_MS").getLong(null));
        check(asked.getHits() == 3, "the app asked twice for one answer");
        VoiceService.stop(CALL + 5);
        givenBack();
        removeMonitor(asked);
    }

    /**
     * The button that allows the {@code nth} question the app put to the system, once it
     * is open: not {@code last}'s, which may still be closing.
     */
    private AccessibilityNodeInfo question(ActivityMonitor asked, int nth,
            AccessibilityNodeInfo last) throws Exception {
        AccessibilityNodeInfo[] allows = new AccessibilityNodeInfo[1];
        until("the app's question " + nth + " did not open", () -> {
            allows[0] = asked.getHits() < nth ? null : button(ALLOW);
            return allows[0] != null
                    && (last == null || allows[0].getWindowId() != last.getWindowId());
        });
        check(asked.getHits() == nth, "the app asked " + asked.getHits() + " times, not " + nth);
        return allows[0];
    }

    /**
     * Answers the question {@code allows} is in with its button {@code id}, once. What
     * comes of it shows whether that was taken: a click on a slow question counts as
     * failed after some seconds, and may still arrive.
     */
    private void answer(AccessibilityNodeInfo allows, String id) throws Exception {
        AccessibilityNodeInfo[] button = new AccessibilityNodeInfo[1];
        until("the question has no such answer", () -> {
            button[0] = button(id);
            return button[0] != null && button[0].getWindowId() == allows.getWindowId();
        });
        button[0].performAction(AccessibilityNodeInfo.ACTION_CLICK);
    }

    /** The button {@code id} of the system's question, if one that shows it is open. */
    private AccessibilityNodeInfo button(String id) {
        AccessibilityNodeInfo root = getUiAutomation().getRootInActiveWindow();
        if (root == null) {
            return null;
        }
        List<AccessibilityNodeInfo> found = root.findAccessibilityNodeInfosByViewId(id);
        return found.isEmpty() ? null : found.get(0);
    }

    private boolean allowed(String permission) {
        return getTargetContext().checkSelfPermission(permission)
                == PackageManager.PERMISSION_GRANTED;
    }

    /**
     * The user blocks the microphone, which silences it as a phone call would, while
     * another app's conversation, which began before or after the call, records as well.
     * All recordings here are one app's: the system never silences only some of them.
     */
    private void endsSilenced(Activity activity, boolean otherFirst) throws Exception {
        begin(activity, CALL, VoiceService.STARTED);
        // The system's news of a recording may reach the main thread too late for a watch:
        // the call is told of the recordings here as well.
        AudioManager.AudioRecordingCallback news = (AudioManager.AudioRecordingCallback)
                get(get(running(), "route"), "microphone");
        int conversation = MediaRecorder.AudioSource.VOICE_COMMUNICATION;
        AudioRecord microphone = recorder(conversation, ENCODING);
        AudioRecord other = recorder(conversation, AudioFormat.ENCODING_PCM_16BIT);
        AudioRecord third =
                recorder(MediaRecorder.AudioSource.MIC, AudioFormat.ENCODING_PCM_16BIT);
        try {
            for (AudioRecord next : otherFirst
                    ? new AudioRecord[] {other, microphone}
                    : new AudioRecord[] {microphone, other}) {
                next.startRecording();
                until("the system does not tell of a recording", () -> recording(next) != null);
            }
            news.onRecordingConfigChanged(audio.getActiveRecordingConfigurations());
            unheard("with its microphone");
            // The call's stream is lost for a moment, and only the other one is silenced.
            microphone.stop();
            until("the system tells of a recording that stopped", () ->
                    recording(microphone) == null);
            silence(true, other);
            news.onRecordingConfigChanged(audio.getActiveRecordingConfigurations());
            unheard("as another's was silenced");
            microphone.startRecording();
            // The system tells of another recording that comes and goes meanwhile, as
            // often as this thread gets to it. That such news does not put the end off
            // is proven where the test tells them itself (looksAgain).
            Integer state = null;
            long deadline = SystemClock.uptimeMillis() + SLOW_MS;
            while (state == null && SystemClock.uptimeMillis() < deadline) {
                third.startRecording();
                state = heard.poll(50, TimeUnit.MILLISECONDS);
                third.stop();
            }
            check(state != null && state == VoiceService.SILENCED,
                    "a silenced call heard " + state);
        } finally {
            shell("cmd sensor_privacy disable 0 microphone");
            third.release();
            other.release();
            microphone.release();
            VoiceService.stop(CALL);
            heard.clear();
        }
    }

    /**
     * What the call does once its microphone was silenced for its time. A microphone that
     * is back by then keeps the call, even if the system did not say so. One that is not
     * ends it, whatever the system told of another recording meanwhile. The call hears of
     * recordings from the test alone, which tells it what the system said before: nothing
     * here is a matter of who is quicker.
     */
    private void looksAgain(Activity activity) throws Exception {
        begin(activity, CALL, VoiceService.STARTED);
        Object route = get(running(), "route");
        AudioManager.AudioRecordingCallback news =
                (AudioManager.AudioRecordingCallback) get(route, "microphone");
        ((AudioManager) get(route, "audio")).unregisterAudioRecordingCallback(news);
        // What the system told of until then is through, too.
        onMain(() -> { });
        long time = field(VoiceRoute.class, "SILENCED_MS").getLong(null);
        AudioRecord microphone =
                recorder(MediaRecorder.AudioSource.VOICE_COMMUNICATION, ENCODING);
        AudioRecord other =
                recorder(MediaRecorder.AudioSource.MIC, AudioFormat.ENCODING_PCM_16BIT);
        ConditionVariable held = new ConditionVariable();
        try {
            microphone.startRecording();
            silence(true, microphone);
            List<AudioRecordingConfiguration> silenced =
                    audio.getActiveRecordingConfigurations();
            silence(false, microphone);
            news.onRecordingConfigChanged(silenced);
            SystemClock.sleep(time);
            Integer early = heardByNow();
            check(early == null, "a call with its microphone back heard " + early);

            silence(true, microphone);
            other.startRecording();
            until("the system does not tell of a recording", () -> recording(other) != null);
            List<AudioRecordingConfiguration> both = audio.getActiveRecordingConfigurations();
            // Its time is up on the main thread only when the test lets go of that: the
            // call was told of both by then. What it heard in that time is taken there, too,
            // in turn: after the end due since the first news, and before one that the news
            // of both put off. No pause of a thread changes that order.
            FutureTask<Integer> inTime = new FutureTask<>(heard::poll);
            activity.runOnUiThread(held::block);
            news.onRecordingConfigChanged(silenced);
            SystemClock.sleep(time);
            activity.runOnUiThread(inTime);
            news.onRecordingConfigChanged(both);
            held.open();
            Integer state = inTime.get(SLOW_MS, TimeUnit.MILLISECONDS);
            check(state != null && state == VoiceService.SILENCED,
                    "a call silenced for its time heard " + state);
        } finally {
            held.open();
            shell("cmd sensor_privacy disable 0 microphone");
            other.release();
            microphone.release();
            VoiceService.stop(CALL);
            heard.clear();
        }
    }

    /** Blocks the microphone, or allows it, until the system says so of {@code record}. */
    private void silence(boolean on, AudioRecord record) throws Exception {
        shell("cmd sensor_privacy " + (on ? "enable" : "disable") + " 0 microphone");
        until("the recording is " + (on ? "not" : "still") + " silenced", () -> {
            AudioRecordingConfiguration recording = recording(record);
            return recording != null && recording.isClientSilenced() == on;
        });
    }

    /** What the system tells of {@code record}, while it records. */
    private AudioRecordingConfiguration recording(AudioRecord record) {
        for (AudioRecordingConfiguration recording : audio.getActiveRecordingConfigurations()) {
            if (recording.getClientAudioSessionId() == record.getAudioSessionId()) {
                return recording;
            }
        }
        return null;
    }

    /** Both calls start before the first's command arrives: it is not the second's. */
    private void startsOnlyItsOwnCall(Activity activity) throws Exception {
        View window = activity.getWindow().getDecorView();
        onMain(() -> {
            start(activity, CALL);
            VoiceService.stop(CALL);
            // As once the app left the screen: the second must not start.
            window.setVisibility(View.INVISIBLE);
            start(activity, CALL + 1);
            window.setVisibility(View.VISIBLE);
        });
        hears(VoiceService.HIDDEN);
        // The system's commands reach the app in the order it gave them: the first
        // call's has come once the one that takes the app off the screen has.
        home(activity);
        Integer late = heard.poll();
        check(late == null, "a refused call heard " + late + " from the last one's command");
        VoiceService.stop(CALL + 1);
        front(activity);

        onMain(() -> {
            start(activity, CALL + 2);
            VoiceService.stop(CALL + 2);
            start(activity, CALL + 3);
        });
        hears(VoiceService.STARTED);
        unheard("as the last one's command ended");
        inCall();
        VoiceService.stop(CALL + 3);
        givenBack();
    }

    /** A locked phone that hides private notifications may still show this one. */
    private void showsOnALockedPhone(Activity activity) throws Exception {
        if (Build.VERSION.SDK_INT >= 33) {
            shell("pm grant " + getTargetContext().getPackageName()
                    + " android.permission.POST_NOTIFICATIONS");
        }
        until("the last call's notification stayed", () -> notification() == null);
        begin(activity, CALL, VoiceService.STARTED);
        Notification[] shown = new Notification[1];
        until("no notification", () -> (shown[0] = notification()) != null);
        check(shown[0].visibility == Notification.VISIBILITY_PUBLIC,
                "a locked phone hides the notification");
        VoiceService.stop(CALL);
        until("the notification stayed", () -> notification() == null);
    }

    /** The service's notification, unless it shows none. */
    private Notification notification() {
        NotificationManager manager =
                getTargetContext().getSystemService(NotificationManager.class);
        for (StatusBarNotification shown : manager.getActiveNotifications()) {
            if (Notification.CATEGORY_SERVICE.equals(shown.getNotification().category)) {
                return shown.getNotification();
            }
        }
        return null;
    }

    /** A part of the audio that cannot be given back does not keep the rest. */
    private void givesTheRestBack(Activity activity) throws Exception {
        begin(activity, CALL, VoiceService.STARTED);
        inCall();
        // The system throws at a callback that is none.
        field(VoiceRoute.class, "microphone").set(get(running(), "route"), null);
        VoiceService.stop(CALL);
        givenBack();
    }

    private static AudioRecord recorder(int source, int encoding) {
        return new AudioRecord(source, SAMPLE_RATE, AudioFormat.CHANNEL_IN_MONO, encoding, 48_000);
    }

    private void shell(String command) throws Exception {
        try (InputStream output = new ParcelFileDescriptor.AutoCloseInputStream(
                getUiAutomation().executeShellCommand(command))) {
            while (output.read() >= 0) {
                // Until the command ended.
            }
        }
    }

    private void keepsTheCall(Activity activity) throws Exception {
        begin(activity, CALL, VoiceService.STARTED);
        inCall();
        VoiceService.stop(CALL);
        givenBack();

        // Another call after that one goes on off the screen.
        begin(activity, CALL + 1, VoiceService.STARTED);
        inCall();
        home(activity);
        inCall();
        // The last call's late stop is not this one's.
        VoiceService.stop(CALL);
        inCall();
        VoiceService.stop(CALL + 1);

        begin(activity, CALL + 2, VoiceService.HIDDEN);
        VoiceService.stop(CALL + 2);
        givenBack();
    }

    private void begin(Activity activity, long id, int expected) throws Exception {
        start(activity, id);
        hears(expected);
    }

    private void start(Activity activity, long id) {
        VoiceService.start(activity, id, SAMPLE_RATE, ENCODING,
                (call, state) -> heard.add(call == id ? state : -1));
    }

    private void hears(int expected) throws Exception {
        Integer state = heard.poll(SLOW_MS, TimeUnit.MILLISECONDS);
        check(state != null && state == expected, "call heard " + state + ", not " + expected);
    }

    /** The call that is on, watched for a while, heard nothing by the end of it. */
    private void unheard(String when) throws Exception {
        passes(WATCHED_MS);
        Integer state = heard.poll();
        check(state == null, "a call heard " + state + " " + when);
    }

    /**
     * Lets {@code time} pass once the app's main thread did what came before, and that do
     * all that was due in it.
     */
    private static void passes(long time) throws Exception {
        onMain(() -> { });
        SystemClock.sleep(time);
        onMain(() -> { });
    }

    /** What the call heard, the app's main thread having done all that was due. */
    private Integer heardByNow() throws Exception {
        onMain(() -> { });
        return heard.poll();
    }

    /** Runs {@code work} on the app's main thread, after all that was due there before. */
    private static void onMain(Runnable work) throws Exception {
        ConditionVariable done = new ConditionVariable();
        new Handler(Looper.getMainLooper()).post(() -> {
            work.run();
            done.open();
        });
        check(done.block(SLOW_MS), "the app's main thread does not go on");
    }

    private void home(Activity activity) throws Exception {
        getUiAutomation().performGlobalAction(AccessibilityService.GLOBAL_ACTION_HOME);
        until("Home left the app on the screen", () ->
                !activity.getWindow().getDecorView().isShown());
    }

    private void front(Activity activity) throws Exception {
        shell("am start -n " + getTargetContext().getPackageName() + "/"
                + StencilActivity.class.getName());
        until("the app did not come back", () ->
                activity.getWindow().getDecorView().isShown());
    }

    /**
     * The service is gone and the audio mode is as before the call, by the service's
     * doing: the app still records its conversation (inCall), which only ends here.
     */
    private void givenBack() throws Exception {
        until("the audio mode was not given back", () ->
                running() == null && audio.getMode() == AudioManager.MODE_NORMAL);
        if (talking != null) {
            talking.release();
            talking = null;
        }
    }

    /**
     * The service holds the microphone in the foreground, and the audio is a call's. The
     * app records a conversation from here on, as native code does during a call: since
     * Android 12 the system takes the audio mode back by itself from an app that set it
     * and, some seconds later, neither plays nor records one. Without the recording the
     * mode would be a matter of how long the test takes, and given back whatever the
     * service does.
     */
    private void inCall() throws Exception {
        if (talking == null) {
            talking = recorder(MediaRecorder.AudioSource.VOICE_COMMUNICATION,
                    AudioFormat.ENCODING_PCM_16BIT);
            talking.startRecording();
            until("the system does not tell of a recording", () -> recording(talking) != null);
        }
        // Android 9 does not say what a service is in the foreground for.
        if (Build.VERSION.SDK_INT >= 29) {
            check(running().getForegroundServiceType()
                    == ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE, "no microphone service");
        }
        until("the audio mode is not a call's", () ->
                audio.getMode() == AudioManager.MODE_IN_COMMUNICATION);
    }

    private static Object get(Object of, String name) throws ReflectiveOperationException {
        return field(of.getClass(), name).get(of);
    }

    private static Field field(Class<?> of, String name) throws ReflectiveOperationException {
        Field field = of.getDeclaredField(name);
        field.setAccessible(true);
        return field;
    }

    private static Service running() throws ReflectiveOperationException {
        return (Service) field(VoiceService.class, "running").get(null);
    }

    private interface Condition {
        boolean met() throws Exception;
    }

    private static void until(String otherwise, Condition condition) throws Exception {
        long deadline = SystemClock.uptimeMillis() + SLOW_MS;
        while (!condition.met()) {
            check(SystemClock.uptimeMillis() < deadline, otherwise);
            SystemClock.sleep(50);
        }
    }

    private static void check(boolean met, String otherwise) {
        if (!met) {
            throw new AssertionError(otherwise);
        }
    }
}
