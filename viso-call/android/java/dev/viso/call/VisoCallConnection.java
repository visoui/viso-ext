package dev.viso.call;

import android.telecom.CallAudioState;
import android.telecom.Connection;
import android.telecom.TelecomManager;
import android.telecom.VideoProfile;

/**
 * One of the app's calls as Telecom has it: self-managed, its sound the app's own in the
 * communication mode. What the system asks of it goes to {@link VisoCall}.
 */
final class VisoCallConnection extends Connection {
    final String id;
    final boolean incoming;
    final boolean video;
    /** The name shown. */
    final String caller;
    /** Whether it is answered or placed: its sound goes. */
    boolean active;
    /** When it was answered or connected, in the wall clock's milliseconds. */
    long since;
    /** The mute the system last told, from a headset's button or the car. */
    private boolean systemMuted;

    VisoCallConnection(VisoCall.Call call, boolean incoming) {
        this.id = call.id;
        this.incoming = incoming;
        this.video = call.video;
        this.caller = call.shown();
        setConnectionProperties(PROPERTY_SELF_MANAGED);
        setAudioModeIsVoip(true);
        setAddress(VisoCall.address(call.handle, call.kind), TelecomManager.PRESENTATION_ALLOWED);
        setCallerDisplayName(caller, TelecomManager.PRESENTATION_ALLOWED);
        setVideoState(video ? VideoProfile.STATE_BIDIRECTIONAL : VideoProfile.STATE_AUDIO_ONLY);
        int capabilities = CAPABILITY_HOLD | CAPABILITY_SUPPORT_HOLD | CAPABILITY_MUTE;
        if (video) {
            capabilities |= CAPABILITY_SUPPORTS_VT_LOCAL_BIDIRECTIONAL
                    | CAPABILITY_SUPPORTS_VT_REMOTE_BIDIRECTIONAL;
        }
        setConnectionCapabilities(capabilities);
    }

    @Override
    public void onShowIncomingCallUi() {
        VisoCall.showRinging(this);
    }

    @Override
    public void onAnswer() {
        VisoCall.answer(this);
    }

    @Override
    public void onAnswer(int videoState) {
        VisoCall.answer(this);
    }

    @Override
    public void onReject() {
        VisoCall.end(this);
    }

    @Override
    public void onReject(String replyMessage) {
        VisoCall.end(this);
    }

    @Override
    public void onDisconnect() {
        VisoCall.dropped(this);
    }

    @Override
    public void onAbort() {
        VisoCall.dropped(this);
    }

    @Override
    public void onHold() {
        VisoCall.hold(this, true);
    }

    @Override
    public void onUnhold() {
        VisoCall.hold(this, false);
    }

    @Override
    public void onPlayDtmfTone(char digit) {
        VisoCall.digits(this, digit);
    }

    @Override
    public void onSilence() {
        VisoCall.silence(this);
    }

    @Override
    @SuppressWarnings("deprecation")
    public void onCallAudioStateChanged(CallAudioState state) {
        if (state != null && state.isMuted() != systemMuted) {
            systemMuted = state.isMuted();
            VisoCall.muted(this, systemMuted);
        }
    }
}
