package dev.viso.call;

import android.telecom.Connection;
import android.telecom.ConnectionRequest;
import android.telecom.ConnectionService;
import android.telecom.PhoneAccountHandle;

/**
 * The self-managed connection service Telecom binds for the app's calls; the app's manifest
 * declares it, guarded by {@code BIND_TELECOM_CONNECTION_SERVICE}.
 */
public final class VisoCallService extends ConnectionService {
    @Override
    public void onCreate() {
        super.onCreate();
        VisoCall.init(this);
    }

    @Override
    public Connection onCreateIncomingConnection(PhoneAccountHandle account,
            ConnectionRequest request) {
        return VisoCall.incoming(request);
    }

    @Override
    public void onCreateIncomingConnectionFailed(PhoneAccountHandle account,
            ConnectionRequest request) {
        VisoCall.refusedIncoming(request);
    }

    @Override
    public Connection onCreateOutgoingConnection(PhoneAccountHandle account,
            ConnectionRequest request) {
        return VisoCall.outgoing(request);
    }

    @Override
    public void onCreateOutgoingConnectionFailed(PhoneAccountHandle account,
            ConnectionRequest request) {
        VisoCall.refusedOutgoing(request);
    }
}
