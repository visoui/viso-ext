package dev.viso.net;

import java.io.IOException;
import java.io.InputStream;
import java.io.InterruptedIOException;
import java.io.OutputStream;
import java.net.ConnectException;
import java.net.CookieHandler;
import java.net.CookieManager;
import java.net.HttpURLConnection;
import java.net.InetSocketAddress;
import java.net.MalformedURLException;
import java.net.NoRouteToHostException;
import java.net.Socket;
import java.net.SocketTimeoutException;
import java.net.URI;
import java.net.URL;
import java.net.UnknownHostException;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.concurrent.LinkedBlockingQueue;

import javax.net.ssl.HttpsURLConnection;
import javax.net.ssl.SSLException;
import javax.net.ssl.SSLPeerUnverifiedException;
import javax.net.ssl.SSLSocket;
import javax.net.ssl.SSLSocketFactory;

/**
 * Requests through HttpURLConnection, each on a thread of its own, told to the native side by
 * key as they go: the head, each chunk of the body, the bytes sent, the end. A chunk's call
 * blocks while the app reads slower, and answers whether to go on.
 */
final class VisoNet implements Runnable {
    // How a request ended, as the native side reads it.
    private static final int DONE = 0;
    private static final int CANCELLED = 1;
    private static final int URL = 2;
    private static final int CONNECT = 3;
    private static final int TLS = 4;
    private static final int TIMEOUT = 5;
    private static final int OTHER = 6;
    private static final int BODY = 7;

    /** The native side could not read the body out. */
    private static final class Unread extends IOException {
        Unread() {
            super("the body could not be read");
        }
    }

    private static final Map<Long, VisoNet> RUNNING = new HashMap<>();

    private final long key;
    private final String method;
    private final String url;
    private final String[] headers;
    private final long length;
    private final int redirects;
    private final int timeout;
    private volatile boolean cancelled;
    private volatile HttpURLConnection connection;

    private VisoNet(long key, String method, String url, String[] headers, long length,
            int redirects, int timeout) {
        this.key = key;
        this.method = method;
        this.url = url;
        this.headers = headers;
        this.length = length;
        this.redirects = redirects;
        this.timeout = timeout;
    }

    /**
     * Sends a request on a thread of its own: `headers` are names and values in turn, `length`
     * the body's, read from the native side as it goes, or -1 for none, `timeout` how long the
     * server may go quiet in milliseconds (0 for no limit).
     */
    static void start(long key, String method, String url, String[] headers, long length,
            int redirects, int timeout) {
        synchronized (RUNNING) {
            if (CookieHandler.getDefault() == null) {
                CookieHandler.setDefault(new CookieManager());
            }
            VisoNet request = new VisoNet(key, method, url, headers, length, redirects, timeout);
            RUNNING.put(key, request);
            Thread thread = new Thread(request, "viso-net");
            thread.setDaemon(true);
            thread.start();
        }
    }

    /** Stops the request under `key`: nothing is told of it after the call it is in. */
    static void cancel(long key) {
        VisoNet request;
        synchronized (RUNNING) {
            request = RUNNING.get(key);
        }
        if (request != null) {
            request.cancelled = true;
            HttpURLConnection connection = request.connection;
            if (connection != null) {
                connection.disconnect();
            }
        }
    }

    @Override
    public void run() {
        int kind = DONE;
        String said = null;
        try {
            send();
        } catch (Throwable error) {
            kind = cancelled ? CANCELLED : kind(error);
            said = error.toString();
        } finally {
            HttpURLConnection connection = this.connection;
            if (connection != null) {
                connection.disconnect();
            }
            synchronized (RUNNING) {
                RUNNING.remove(key);
            }
        }
        nativeDone(key, cancelled ? CANCELLED : kind, said);
    }

    /**
     * Opens a WebSocket's connection on a thread of its own, through the system's TLS where
     * `secure`, and sends `opening`, the native side's handshake; what comes is told by key.
     */
    static Object socketOpen(long key, String host, int port, boolean secure, byte[] opening) {
        VisoSocket socket = new VisoSocket(key, host, port, secure, opening);
        Thread thread = new Thread(socket, "viso-net socket");
        thread.setDaemon(true);
        thread.start();
        return socket;
    }

    /** Sends `frame` once those before it went. */
    static void socketSend(Object socket, byte[] frame) {
        ((VisoSocket) socket).send(frame);
    }

    /** Closes the connection at once. */
    static void socketClose(Object socket) {
        ((VisoSocket) socket).close();
    }

    /** The process's cookies for `url`, as a `Cookie` field's value, or null. */
    static String cookies(String url) {
        CookieHandler handler = CookieHandler.getDefault();
        if (handler == null) {
            return null;
        }
        try {
            List<String> cookies = handler.get(new URI(url),
                    Collections.<String, List<String>>emptyMap()).get("Cookie");
            return cookies == null || cookies.isEmpty() ? null : String.join("; ", cookies);
        } catch (Exception error) {
            return null;
        }
    }

    static int kind(Throwable error) {
        if (error instanceof Unread) {
            return BODY;
        }
        if (error instanceof MalformedURLException || error instanceof IllegalArgumentException) {
            return URL;
        }
        if (error instanceof SocketTimeoutException) {
            return TIMEOUT;
        }
        if (error instanceof SSLException) {
            return TLS;
        }
        if (error instanceof UnknownHostException || error instanceof ConnectException
                || error instanceof NoRouteToHostException) {
            return CONNECT;
        }
        if (error instanceof InterruptedIOException) {
            return CANCELLED;
        }
        return error instanceof IOException ? CONNECT : OTHER;
    }

    private void send() throws IOException {
        String method = this.method;
        long length = this.length;
        String[] headers = this.headers;
        URL at = new URL(url);
        int left = redirects;
        while (true) {
            HttpURLConnection connection = (HttpURLConnection) at.openConnection();
            this.connection = connection;
            if (cancelled) {
                return;
            }
            connection.setInstanceFollowRedirects(false);
            connection.setRequestMethod(method);
            connection.setConnectTimeout(timeout);
            connection.setReadTimeout(timeout);
            for (int i = 0; i + 1 < headers.length; i += 2) {
                connection.addRequestProperty(headers[i], headers[i + 1]);
            }
            if (length >= 0) {
                connection.setDoOutput(true);
                connection.setFixedLengthStreamingMode(length);
                try (OutputStream out = connection.getOutputStream()) {
                    byte[] buffer = new byte[64 * 1024];
                    long sent = 0;
                    while (sent < length) {
                        int n = nativeRead(key, sent, buffer);
                        if (n <= 0) {
                            throw new Unread();
                        }
                        out.write(buffer, 0, n);
                        sent += n;
                        nativeSent(key, sent, length);
                    }
                }
            }
            int status = connection.getResponseCode();
            String location = connection.getHeaderField("Location");
            if (status >= 300 && status < 400 && status != 304 && location != null && left > 0) {
                left--;
                URL next = new URL(at, location);
                // As browsers do: a 303, and a 301 or 302 after a POST, are fetched.
                if ((status == 303 && !"HEAD".equals(method))
                        || ((status == 301 || status == 302) && "POST".equals(method))) {
                    method = "GET";
                    length = -1;
                    headers = without(headers, "content-type");
                }
                // Another origin is not told the request's credentials.
                if (!origin(next).equals(origin(at))) {
                    headers = without(headers, "authorization", "cookie");
                }
                at = next;
                connection.disconnect();
                continue;
            }
            List<String> fields = new ArrayList<>();
            for (Map.Entry<String, List<String>> field : connection.getHeaderFields().entrySet()) {
                if (field.getKey() == null) {
                    continue;
                }
                for (String value : field.getValue()) {
                    fields.add(field.getKey());
                    fields.add(value);
                }
            }
            nativeHead(key, status, fields.toArray(new String[0]), connection.getURL().toString());
            InputStream in = status >= 400 ? connection.getErrorStream() : null;
            if (in == null && !"HEAD".equals(method) && status != 204 && status != 304) {
                try {
                    in = connection.getInputStream();
                } catch (IOException error) {
                    in = connection.getErrorStream();
                }
            }
            if (in == null) {
                return;
            }
            try (InputStream stream = in) {
                byte[] buffer = new byte[64 * 1024];
                int n;
                while ((n = stream.read(buffer)) >= 0) {
                    if (n > 0 && !nativeData(key, buffer, n)) {
                        cancelled = true;
                        return;
                    }
                }
            }
            return;
        }
    }

    /** `url`'s scheme, host and port, which two URLs of one origin share. */
    private static String origin(URL url) {
        int port = url.getPort() < 0 ? url.getDefaultPort() : url.getPort();
        return (url.getProtocol() + "://" + url.getHost() + ":" + port).toLowerCase(Locale.ROOT);
    }

    /** `headers`, names and values in turn, without the fields `names` (lower case). */
    private static String[] without(String[] headers, String... names) {
        List<String> kept = new ArrayList<>();
        for (int i = 0; i + 1 < headers.length; i += 2) {
            if (!Arrays.asList(names).contains(headers[i].toLowerCase(Locale.ROOT))) {
                kept.add(headers[i]);
                kept.add(headers[i + 1]);
            }
        }
        return kept.toArray(new String[0]);
    }

    private static native void nativeHead(long key, int status, String[] headers, String url);

    private static native boolean nativeData(long key, byte[] data, int length);

    /** Reads the body from `offset` into `buffer`: how much, or -1 where it could not. */
    private static native int nativeRead(long key, long offset, byte[] buffer);

    private static native void nativeSent(long key, long sent, long total);

    private static native void nativeDone(long key, int kind, String said);

    /** Bytes of a socket came; blocks while the app reads slower, and answers whether to go on. */
    static native boolean nativeSocketData(long key, byte[] data, int length);

    /** A socket's frame went. */
    static native void nativeSocketSent(long key);

    /** A socket's connection ended, as `kind` says. */
    static native void nativeSocketDone(long key, int kind, String said);
}

/**
 * A WebSocket's connection: its bytes read on the thread it is opened on and handed to the native
 * side, which speaks the protocol; frames written in order on a thread of their own, the connection
 * closed once the last went.
 */
final class VisoSocket implements Runnable {
    private static final byte[] END = new byte[0];

    private final long key;
    private final String host;
    private final int port;
    private final boolean secure;
    private final byte[] opening;
    private final LinkedBlockingQueue<byte[]> out = new LinkedBlockingQueue<>();
    private volatile Socket socket;
    private volatile boolean closed;

    VisoSocket(long key, String host, int port, boolean secure, byte[] opening) {
        this.key = key;
        this.host = host;
        this.port = port;
        this.secure = secure;
        this.opening = opening;
    }

    void send(byte[] frame) {
        out.offer(frame);
    }

    void close() {
        closed = true;
        shut(socket);
        out.offer(END);
    }

    private static void shut(Socket socket) {
        if (socket != null) {
            try {
                socket.close();
            } catch (IOException ignored) {
                // Closed as far as it goes.
            }
        }
    }

    @Override
    public void run() {
        int kind = 0;
        String said = null;
        try {
            Socket plain = new Socket();
            socket = plain;
            if (closed) {
                throw new InterruptedIOException("given up");
            }
            plain.setTcpNoDelay(true);
            plain.setKeepAlive(true);
            plain.connect(new InetSocketAddress(host, port));
            Socket connected = plain;
            if (secure) {
                SSLSocket tls = (SSLSocket) ((SSLSocketFactory) SSLSocketFactory.getDefault())
                        .createSocket(plain, host, port, true);
                socket = tls;
                tls.startHandshake();
                if (!HttpsURLConnection.getDefaultHostnameVerifier().verify(host, tls.getSession())) {
                    throw new SSLPeerUnverifiedException("the certificate is not for " + host);
                }
                connected = tls;
            }
            if (closed) {
                throw new InterruptedIOException("given up");
            }
            OutputStream stream = connected.getOutputStream();
            stream.write(opening);
            stream.flush();
            Socket writing = connected;
            Thread writer = new Thread(() -> write(writing, stream), "viso-net socket out");
            writer.setDaemon(true);
            writer.start();
            InputStream in = connected.getInputStream();
            byte[] buffer = new byte[64 * 1024];
            int n;
            while ((n = in.read(buffer)) >= 0) {
                if (n > 0 && !VisoNet.nativeSocketData(key, buffer, n)) {
                    break;
                }
            }
        } catch (Throwable error) {
            kind = closed ? 1 : VisoNet.kind(error);
            said = error.toString();
        } finally {
            out.offer(END);
        }
        VisoNet.nativeSocketDone(key, kind, said);
    }

    /** Writes each frame as it is sent, then closes the connection. */
    private void write(Socket connected, OutputStream stream) {
        try {
            while (true) {
                byte[] frame = out.take();
                if (frame == END) {
                    break;
                }
                stream.write(frame);
                stream.flush();
                VisoNet.nativeSocketSent(key);
            }
        } catch (Exception ignored) {
            // The reading side tells how it ended.
        } finally {
            shut(connected);
        }
    }
}
