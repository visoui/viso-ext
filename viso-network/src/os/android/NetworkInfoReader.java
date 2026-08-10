package viso.network;

import android.app.Activity;
import android.content.Context;
import android.net.ConnectivityManager;
import android.net.LinkAddress;
import android.net.LinkProperties;
import android.net.wifi.WifiInfo;
import android.net.wifi.WifiManager;
import android.os.Build;

import java.net.Inet4Address;
import java.net.Inet6Address;
import java.net.InetAddress;
import java.net.InterfaceAddress;
import java.net.NetworkInterface;

/**
 * On-demand Wi-Fi network info reader, bundled as a dex and loaded via
 * {@code InMemoryDexClassLoader}. Every method is static and takes the host
 * {@link Activity} so Rust can call it without holding any Java instance.
 *
 * <p>This is a straight port of the reference plugin's Kotlin {@code NetworkInfo}
 * class. Each getter returns {@code null} when the value is unavailable (no
 * Wi-Fi, missing permission, ...); Rust maps that to {@code Ok(None)}. Any
 * checked exception is swallowed and reported as {@code null} rather than
 * crossing the JNI boundary.</p>
 */
public final class NetworkInfoReader {

    private NetworkInfoReader() {}

    private static WifiManager wifiManager(Activity activity) {
        // The application context avoids leaking the activity and matches how
        // the reference obtains the (application-scoped) WifiManager.
        return (WifiManager)
                activity.getApplicationContext().getSystemService(Context.WIFI_SERVICE);
    }

    private static ConnectivityManager connectivityManager(Activity activity) {
        return (ConnectivityManager)
                activity.getApplicationContext().getSystemService(Context.CONNECTIVITY_SERVICE);
    }

    @SuppressWarnings("deprecation")
    private static WifiInfo wifiInfo(Activity activity) {
        WifiManager wm = wifiManager(activity);
        // Using the deprecated `connectionInfo` to read info on demand, matching
        // the reference. May be null if Wi-Fi is off.
        return wm != null ? wm.getConnectionInfo() : null;
    }

    public static String getWifiName(Activity activity) {
        WifiInfo info = wifiInfo(activity);
        return info != null ? info.getSSID() : null;
    }

    public static String getWifiBSSID(Activity activity) {
        WifiInfo info = wifiInfo(activity);
        return info != null ? info.getBSSID() : null;
    }

    public static String getWifiIPAddress(Activity activity) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            ConnectivityManager cm = connectivityManager(activity);
            if (cm == null) {
                return null;
            }
            LinkProperties props = cm.getLinkProperties(cm.getActiveNetwork());
            if (props == null) {
                return null;
            }
            for (LinkAddress linkAddress : props.getLinkAddresses()) {
                String host = linkAddress.getAddress().getHostAddress();
                if (host != null && host.contains(".")) {
                    return host;
                }
            }
            return null;
        } else {
            WifiInfo info = wifiInfo(activity);
            if (info == null) {
                return null;
            }
            @SuppressWarnings("deprecation")
            int interfaceIp = info.getIpAddress();
            return interfaceIp != 0 ? formatIPAddress(interfaceIp) : null;
        }
    }

    public static String getWifiSubnetMask(Activity activity) {
        String ip = getWifiIPAddress(activity);
        if (ip == null) {
            return null;
        }
        try {
            InetAddress inetAddress = InetAddress.getByName(ip);
            String subnet = getIPv4Subnet(inetAddress);
            return subnet.isEmpty() ? null : subnet;
        } catch (Exception e) {
            return null;
        }
    }

    public static String getBroadcastIP(Activity activity) {
        String ip = getWifiIPAddress(activity);
        if (ip == null) {
            return null;
        }
        try {
            InetAddress inetAddress = InetAddress.getByName(ip);
            NetworkInterface ni = NetworkInterface.getByInetAddress(inetAddress);
            if (ni == null) {
                return null;
            }
            for (InterfaceAddress ia : ni.getInterfaceAddresses()) {
                if (!ia.getAddress().isLoopbackAddress() && ia.getBroadcast() != null) {
                    return ia.getBroadcast().getHostAddress();
                }
            }
        } catch (Exception e) {
            return null;
        }
        return null;
    }

    public static String getIpV6(Activity activity) {
        String ip = getWifiIPAddress(activity);
        if (ip == null) {
            return null;
        }
        try {
            InetAddress inetAddress = InetAddress.getByName(ip);
            NetworkInterface ni = NetworkInterface.getByInetAddress(inetAddress);
            if (ni == null) {
                return null;
            }
            for (InterfaceAddress ia : ni.getInterfaceAddresses()) {
                InetAddress address = ia.getAddress();
                if (!address.isLoopbackAddress() && address instanceof Inet6Address) {
                    String host = address.getHostAddress();
                    if (host != null) {
                        // Strip any `%zone` scope id.
                        return host.split("%")[0];
                    }
                }
            }
        } catch (Exception e) {
            return null;
        }
        return null;
    }

    public static String getGatewayIPAddress(Activity activity) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            ConnectivityManager cm = connectivityManager(activity);
            if (cm == null) {
                return null;
            }
            LinkProperties props = cm.getLinkProperties(cm.getActiveNetwork());
            if (props == null || props.getDhcpServerAddress() == null) {
                return null;
            }
            return props.getDhcpServerAddress().getHostAddress();
        } else {
            WifiManager wm = wifiManager(activity);
            if (wm == null) {
                return null;
            }
            @SuppressWarnings("deprecation")
            android.net.DhcpInfo dhcpInfo = wm.getDhcpInfo();
            if (dhcpInfo == null || dhcpInfo.gateway == 0) {
                return null;
            }
            return formatIPAddress(dhcpInfo.gateway);
        }
    }

    private static String formatIPAddress(int intIP) {
        return String.format(
                "%d.%d.%d.%d",
                intIP & 0xFF,
                (intIP >> 8) & 0xFF,
                (intIP >> 16) & 0xFF,
                (intIP >> 24) & 0xFF);
    }

    private static String getIPv4Subnet(InetAddress inetAddress) {
        try {
            NetworkInterface ni = NetworkInterface.getByInetAddress(inetAddress);
            if (ni == null) {
                return "";
            }
            for (InterfaceAddress ia : ni.getInterfaceAddresses()) {
                if (!ia.getAddress().isLoopbackAddress() && ia.getAddress() instanceof Inet4Address) {
                    InetAddress prefix =
                            getIPv4SubnetFromNetPrefixLength(ia.getNetworkPrefixLength());
                    if (prefix != null) {
                        String host = prefix.getHostAddress();
                        if (host != null) {
                            return host;
                        }
                    }
                }
            }
        } catch (Exception e) {
            return "";
        }
        return "";
    }

    private static InetAddress getIPv4SubnetFromNetPrefixLength(int netPrefixLength) {
        int shift = 1 << 31;
        for (int i = netPrefixLength - 1; i >= 1; i--) {
            shift = shift >> 1;
        }
        String subnet =
                ((shift >> 24) & 255)
                        + "."
                        + ((shift >> 16) & 255)
                        + "."
                        + ((shift >> 8) & 255)
                        + "."
                        + (shift & 255);
        try {
            return InetAddress.getByName(subnet);
        } catch (Exception e) {
            return null;
        }
    }
}
