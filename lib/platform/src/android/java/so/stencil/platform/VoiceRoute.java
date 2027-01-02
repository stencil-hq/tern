package so.stencil.platform;

import android.content.Context;
import android.media.AudioAttributes;
import android.media.AudioDeviceCallback;
import android.media.AudioDeviceInfo;
import android.media.AudioFocusRequest;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioRecordingConfiguration;
import android.media.MediaRecorder;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import java.util.Arrays;
import java.util.HashSet;
import java.util.List;
import java.util.Set;

/**
 * The system's audio during a voice call: other apps' sound gives way, the phone is in
 * its mode for conversations (echo cancellation, the call's volume), and both ends run
 * on the best of PREFERRED that is connected, chosen again when a device comes or
 * goes. A call whose microphone the system silences ends (Microphone). close() gives all
 * of it back.
 */
final class VoiceRoute extends AudioDeviceCallback {
    /**
     * Best first: headsets, what the user plugged in before what connects by itself (a
     * watch), then the loudspeaker, as the phone is not at the ear. BLE_HEADSET is
     * Android 12's.
     */
    private static final int[] PREFERRED = {
        AudioDeviceInfo.TYPE_WIRED_HEADSET,
        AudioDeviceInfo.TYPE_WIRED_HEADPHONES,
        AudioDeviceInfo.TYPE_USB_HEADSET,
        AudioDeviceInfo.TYPE_USB_DEVICE,
        AudioDeviceInfo.TYPE_BLE_HEADSET,
        AudioDeviceInfo.TYPE_HEARING_AID,
        AudioDeviceInfo.TYPE_BLUETOOTH_SCO,
        AudioDeviceInfo.TYPE_BUILTIN_SPEAKER,
    };

    /**
     * How long the system may silence the microphone before the call ends. It does so in
     * passing (22 ms were seen) while two apps that record come and go.
     */
    private static final long SILENCED_MS = 250;

    private static final String TAG = "stencil";

    private final AudioManager audio;
    private final AudioFocusRequest focus;
    private final Handler main = new Handler(Looper.getMainLooper());
    private final Microphone microphone;
    private final Runnable end = this::endSilenced;
    // What native code records, beside mono (an AudioFormat's).
    private final int sampleRate;
    private final int encoding;
    // Before Android 12: Bluetooth's audio link was asked for.
    private boolean bluetooth;
    private boolean closed;

    VoiceRoute(Context context, int sampleRate, int encoding) {
        this.sampleRate = sampleRate;
        this.encoding = encoding;
        audio = context.getSystemService(AudioManager.class);
        focus = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT)
                .setAudioAttributes(new AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_VOICE_COMMUNICATION)
                        .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                        .build())
                .build();
        microphone = new Microphone();
        try {
            audio.requestAudioFocus(focus);
            audio.setMode(AudioManager.MODE_IN_COMMUNICATION);
            pick();
            audio.registerAudioDeviceCallback(this, main);
            audio.registerAudioRecordingCallback(microphone, main);
        } catch (RuntimeException e) {
            close();
            throw e;
        }
    }

    /**
     * Ends the call when the system silences its microphone: for a phone call once it is
     * answered, for another app, or because the user blocked it. The system tells of
     * every app's recordings but not whose they are: the call's came up after the call
     * did, for voice communication and as native code records. Should another app's look
     * the same, one of them that is heard keeps the call: a silence is missed rather than
     * a healthy call ended. A microphone that is gone is native code's to notice.
     */
    private final class Microphone extends AudioManager.AudioRecordingCallback {
        // The sessions of the recordings from before the call.
        private final Set<Integer> others = new HashSet<>();
        // `end` was set to run.
        private boolean silenced;

        Microphone() {
            for (AudioRecordingConfiguration other : audio.getActiveRecordingConfigurations()) {
                others.add(other.getClientAudioSessionId());
            }
        }

        @Override
        public void onRecordingConfigChanged(List<AudioRecordingConfiguration> recordings) {
            // Android 9 does not say what it silences.
            if (Build.VERSION.SDK_INT < 29) {
                return;
            }
            boolean now = isSilenced(recordings);
            synchronized (VoiceRoute.this) {
                // News of other apps' recordings leaves the time running.
                if (closed || now == silenced) {
                    return;
                }
                silenced = now;
                if (now) {
                    main.postDelayed(end, SILENCED_MS);
                } else {
                    main.removeCallbacks(end);
                }
            }
        }

        private boolean isSilenced(List<AudioRecordingConfiguration> recordings) {
            boolean recorded = false;
            boolean heard = false;
            for (AudioRecordingConfiguration recording : recordings) {
                if (isOwn(recording)) {
                    recorded = true;
                    heard |= !recording.isClientSilenced();
                }
            }
            return recorded && !heard;
        }

        private boolean isOwn(AudioRecordingConfiguration recording) {
            AudioFormat format = recording.getClientFormat();
            return recording.getClientAudioSource()
                            == MediaRecorder.AudioSource.VOICE_COMMUNICATION
                    && format.getSampleRate() == sampleRate
                    && format.getChannelCount() == 1
                    && format.getEncoding() == encoding
                    && !others.contains(recording.getClientAudioSessionId());
        }
    }

    /** The time is up: the callback may not have told yet that the microphone is back. */
    private void endSilenced() {
        synchronized (this) {
            microphone.silenced = !closed
                    && microphone.isSilenced(audio.getActiveRecordingConfigurations());
            if (!microphone.silenced) {
                return;
            }
        }
        VoiceService.silenced();
    }

    @Override
    public void onAudioDevicesAdded(AudioDeviceInfo[] added) {
        pick();
    }

    @Override
    public void onAudioDevicesRemoved(AudioDeviceInfo[] removed) {
        pick();
    }

    private synchronized void pick() {
        if (closed) {
            return;
        }
        if (Build.VERSION.SDK_INT >= 31) {
            AudioDeviceInfo best = best(audio.getAvailableCommunicationDevices());
            if (best != null) {
                audio.setCommunicationDevice(best);
            }
            return;
        }
        AudioDeviceInfo best =
                best(Arrays.asList(audio.getDevices(AudioManager.GET_DEVICES_OUTPUTS)));
        int type = best == null ? AudioDeviceInfo.TYPE_UNKNOWN : best.getType();
        useBluetooth(type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO);
        audio.setSpeakerphoneOn(type == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER);
    }

    private static AudioDeviceInfo best(List<AudioDeviceInfo> devices) {
        for (int type : PREFERRED) {
            for (AudioDeviceInfo device : devices) {
                if (device.getType() == type) {
                    return device;
                }
            }
        }
        return null;
    }

    @SuppressWarnings("deprecation")
    private void useBluetooth(boolean on) {
        if (bluetooth == on) {
            return;
        }
        bluetooth = on;
        if (on) {
            audio.startBluetoothSco();
        } else {
            audio.stopBluetoothSco();
        }
        audio.setBluetoothScoOn(on);
    }

    /**
     * Gives the system's audio back, the rest of it too when a part fails; a device that
     * comes or goes later changes nothing.
     */
    synchronized void close() {
        closed = true;
        main.removeCallbacks(end);
        Runnable[] parts = {
            () -> audio.unregisterAudioDeviceCallback(this),
            () -> audio.unregisterAudioRecordingCallback(microphone),
            () -> useBluetooth(false),
            () -> {
                if (Build.VERSION.SDK_INT >= 31) {
                    audio.clearCommunicationDevice();
                } else {
                    audio.setSpeakerphoneOn(false);
                }
            },
            () -> audio.setMode(AudioManager.MODE_NORMAL),
            () -> audio.abandonAudioFocusRequest(focus),
        };
        for (Runnable part : parts) {
            try {
                part.run();
            } catch (RuntimeException e) {
                Log.w(TAG, "cannot give back a part of the call's audio", e);
            }
        }
    }
}
