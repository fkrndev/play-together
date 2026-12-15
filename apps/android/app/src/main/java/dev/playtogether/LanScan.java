package dev.playtogether;

import android.content.Context;
import android.net.nsd.NsdManager;
import android.net.nsd.NsdServiceInfo;
import android.os.Handler;

import java.nio.charset.StandardCharsets;
import java.util.ArrayDeque;
import java.util.Map;

/**
 * Browses `_playtogether._udp` on the LAN via Android NSD and reports
 * resolved hosts to the listener (events posted on the main thread).
 * The mDNS instance name is the host id, so it doubles as the stable
 * key for add/remove events. NsdManager only allows one resolveService
 * call in flight — discoveries queue and resolve serially.
 */
public class LanScan {

    public interface Listener {
        void onHost(String key, String name, String addr);
        void onLost(String key);
    }

    private final NsdManager nsd;
    private final Handler handler;
    private final Listener listener;
    private android.net.wifi.WifiManager.MulticastLock mcastLock;
    private NsdManager.DiscoveryListener discovery;
    private final ArrayDeque<NsdServiceInfo> pending = new ArrayDeque<>();
    private boolean resolving;

    public LanScan(Context ctx, Handler handler, Listener listener) {
        this.nsd = (NsdManager) ctx.getSystemService(Context.NSD_SERVICE);
        this.handler = handler;
        this.listener = listener;
        android.net.wifi.WifiManager wifi = (android.net.wifi.WifiManager)
                ctx.getApplicationContext().getSystemService(Context.WIFI_SERVICE);
        if (wifi != null) {
            mcastLock = wifi.createMulticastLock("pt-lanscan");
            mcastLock.setReferenceCounted(false);
        }
    }

    public void start() {
        stop();
        if (mcastLock != null && !mcastLock.isHeld()) mcastLock.acquire();
        discovery = new NsdManager.DiscoveryListener() {
            public void onDiscoveryStarted(String type) {}
            public void onDiscoveryStopped(String type) {}
            public void onServiceFound(NsdServiceInfo info) {
                pending.add(info);
                resolveNext();
            }
            public void onServiceLost(NsdServiceInfo info) {
                String key = info.getServiceName();
                handler.post(() -> listener.onLost(key));
            }
            public void onStartDiscoveryFailed(String type, int code) {}
            public void onStopDiscoveryFailed(String type, int code) {}
        };
        nsd.discoverServices("_playtogether._udp",
                NsdManager.PROTOCOL_DNS_SD, discovery);
    }

    public void stop() {
        if (discovery != null) {
            try {
                nsd.stopServiceDiscovery(discovery);
            } catch (IllegalArgumentException ignored) {}
            discovery = null;
        }
        pending.clear();
        resolving = false;
        if (mcastLock != null && mcastLock.isHeld()) mcastLock.release();
    }

    private void resolveNext() {
        if (resolving) return;
        NsdServiceInfo next = pending.poll();
        if (next == null) return;
        resolving = true;
        try {
            nsd.resolveService(next, new NsdManager.ResolveListener() {
                public void onResolveFailed(NsdServiceInfo info, int code) {
                    resolving = false;
                    resolveNext();
                }
                public void onServiceResolved(NsdServiceInfo info) {
                    resolving = false;
                    postResolved(info);
                    resolveNext();
                }
            });
        } catch (IllegalArgumentException | IllegalStateException e) {
            resolving = false;
        }
    }

    private void postResolved(NsdServiceInfo info) {
        if (info.getHost() == null) return;
        String key = info.getServiceName();
        String name = key;
        Map<String, byte[]> attrs = info.getAttributes();
        if (attrs != null) {
            byte[] n = attrs.get("name");
            if (n != null && n.length > 0)
                name = new String(n, StandardCharsets.UTF_8);
        }
        String addr = info.getHost().getHostAddress() + ":" + info.getPort();
        String fName = name;
        handler.post(() -> listener.onHost(key, fName, addr));
    }
}
