/* This file is compiled by build.rs. */

package viso.connectivity;

import android.content.Context;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;

/**
 * A small helper that reads {@link ConnectivityManager} transports and observes
 * default-network changes, forwarding the active connection types back into
 * Rust via a registered native method.
 *
 * <p>The active types are encoded as a bitmask whose bits match the
 * {@code ConnectivityType} mapping in {@code os/android/mod.rs}:
 * bit 0 = Bluetooth, 1 = Wifi, 2 = Ethernet, 3 = Mobile, 4 = Vpn.
 * A mask of 0 means "no connectivity" (Rust maps it to {@code None}).
 */
public class ConnectivityReceiver {
    // Must match the bit positions in `os/android/callback.rs`.
    private static final int MASK_BLUETOOTH = 1 << 0;
    private static final int MASK_WIFI = 1 << 1;
    private static final int MASK_ETHERNET = 1 << 2;
    private static final int MASK_MOBILE = 1 << 3;
    private static final int MASK_VPN = 1 << 4;

    /*
     * The name and signature of this method must be kept in sync with
     * `RUST_CALLBACK_NAME` and `RUST_CALLBACK_SIGNATURE` in `callback.rs`.
     */
    private static native void rustCallback(long callbackPtr, int mask);

    /** The Rust-side callback pointer this receiver forwards changes to. */
    private long callbackPtr;

    /** The registered network callback, kept so we can unregister it. */
    private ConnectivityManager.NetworkCallback networkCallback;

    private ConnectivityReceiver(long callbackPtr) {
        this.callbackPtr = callbackPtr;
    }

    private static ConnectivityManager manager(Context context) {
        return (ConnectivityManager)
                context.getApplicationContext().getSystemService(Context.CONNECTIVITY_SERVICE);
    }

    /** Reads the bitmask of currently-active connection types (0 = offline). */
    public static int readTypes(Context context) {
        ConnectivityManager cm = manager(context);
        if (cm == null) {
            return 0;
        }
        Network network = cm.getActiveNetwork();
        if (network == null) {
            return 0;
        }
        NetworkCapabilities caps = cm.getNetworkCapabilities(network);
        return maskFromCapabilities(caps);
    }

    /**
     * Registers a default-network callback that forwards changes to Rust.
     * Returns the receiver so the caller can hand its handle back to
     * {@link #stopWatching}.
     */
    public static ConnectivityReceiver startWatching(Context context, long callbackPtr) {
        final ConnectivityReceiver receiver = new ConnectivityReceiver(callbackPtr);
        ConnectivityManager cm = manager(context);
        if (cm == null) {
            return receiver;
        }
        receiver.networkCallback =
                new ConnectivityManager.NetworkCallback() {
                    @Override
                    public void onCapabilitiesChanged(
                            Network network, NetworkCapabilities caps) {
                        receiver.dispatch(maskFromCapabilities(caps));
                    }

                    @Override
                    public void onLost(Network network) {
                        receiver.dispatch(0);
                    }

                    @Override
                    public void onUnavailable() {
                        receiver.dispatch(0);
                    }
                };
        cm.registerDefaultNetworkCallback(receiver.networkCallback);
        return receiver;
    }

    /** Unregisters a receiver previously returned by {@link #startWatching}. */
    public static void stopWatching(Context context, ConnectivityReceiver receiver) {
        if (receiver == null) {
            return;
        }
        ConnectivityManager cm = manager(context);
        if (cm != null && receiver.networkCallback != null) {
            try {
                cm.unregisterNetworkCallback(receiver.networkCallback);
            } catch (IllegalArgumentException ignored) {
                // Already unregistered; nothing to do.
            }
        }
        receiver.networkCallback = null;
        receiver.callbackPtr = 0;
    }

    private void dispatch(int mask) {
        if (callbackPtr != 0) {
            rustCallback(callbackPtr, mask);
        }
    }

    private static int maskFromCapabilities(NetworkCapabilities caps) {
        if (caps == null) {
            return 0;
        }
        int mask = 0;
        if (caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)) {
            mask |= MASK_WIFI;
        }
        if (caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR)) {
            mask |= MASK_MOBILE;
        }
        if (caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)) {
            mask |= MASK_ETHERNET;
        }
        if (caps.hasTransport(NetworkCapabilities.TRANSPORT_BLUETOOTH)) {
            mask |= MASK_BLUETOOTH;
        }
        if (caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)) {
            mask |= MASK_VPN;
        }
        return mask;
    }
}
