package io.github.rippelz.rustudio;

import android.content.Context;
import android.net.nsd.NsdManager;
import android.net.nsd.NsdServiceInfo;
import android.net.wifi.WifiManager;
import android.os.Build;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.nio.charset.StandardCharsets;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.Iterator;
import java.util.List;
import java.util.Map;
import java.util.UUID;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/** Keep all mutable discovery state synchronized per search.
 * Old callbacks cannot publish after the user leaves Connect to PC. */
final class DeviceDiscovery {
    volatile String snapshot = "[]";
    private volatile String browseJson = "[]";
    private volatile boolean browseFailed;
    private volatile boolean requestFailed;
    private volatile Search search;
    private volatile Registration registration;
    private WifiManager.MulticastLock multicastLock;

    private synchronized void updateSnapshot() {
        snapshot = (browseFailed || requestFailed) ? "error" : browseJson;
    }

    private synchronized void updateMulticastLock(Context ctx) {
        boolean needed = search != null || registration != null;
        if (!needed) {
            if (multicastLock != null) {
                try {
                    if (multicastLock.isHeld()) multicastLock.release();
                } catch (RuntimeException ignored) {}
                multicastLock = null;
            }
            return;
        }
        try {
            if (multicastLock == null) {
                WifiManager wifi = (WifiManager) ctx.getApplicationContext()
                        .getSystemService(Context.WIFI_SERVICE);
                if (wifi != null) {
                    multicastLock = wifi.createMulticastLock("rustudio-device-play");
                    multicastLock.setReferenceCounted(false);
                }
            }
            if (multicastLock != null && !multicastLock.isHeld()) {
                multicastLock.acquire();
            }
        } catch (RuntimeException ignored) {}
    }

    void browse(Context ctx, boolean on) {
        Search old = search;
        search = null;
        if (old != null) {
            old.stop();
        }
        browseFailed = false;
        browseJson = "[]";
        updateSnapshot();
        if (!on) {
            updateMulticastLock(ctx);
            return;
        }
        try {
            NsdManager manager = (NsdManager) ctx.getSystemService(Context.NSD_SERVICE);
            if (manager == null) {
                browseFailed = true;
                updateSnapshot();
                updateMulticastLock(ctx);
                return;
            }
            Search next = new Search(manager);
            search = next;
            updateMulticastLock(ctx);
            next.manager.discoverServices("_rustudio._udp", NsdManager.PROTOCOL_DNS_SD, next);
        } catch (RuntimeException e) {
            search = null;
            browseFailed = true;
            updateSnapshot();
            updateMulticastLock(ctx);
        }
    }

    void request(Context ctx, int port, String target, String invite) {
        Registration old = registration;
        registration = null;
        if (old != null) {
            old.stop();
        }
        requestFailed = false;
        updateSnapshot();
        if (port < 1024 || port > 65535
                || target == null || target.isEmpty()
                || invite == null || invite.isEmpty()) {
            updateMulticastLock(ctx);
            return;
        }
        try {
            NsdManager manager = (NsdManager) ctx.getSystemService(Context.NSD_SERVICE);
            if (manager == null) {
                requestFailed = true;
                updateSnapshot();
                updateMulticastLock(ctx);
                return;
            }
            NsdServiceInfo info = new NsdServiceInfo();
            info.setServiceName("Rustudio-" + UUID.randomUUID().toString().substring(0, 8));
            info.setServiceType("_rustudio-join._udp");
            info.setPort(port);
            info.setAttribute("target", target);
            info.setAttribute("lobby", invite);
            Registration next = new Registration(manager);
            registration = next;
            updateMulticastLock(ctx);
            manager.registerService(info, NsdManager.PROTOCOL_DNS_SD, next);
        } catch (RuntimeException e) {
            registration = null;
            requestFailed = true;
            updateSnapshot();
            updateMulticastLock(ctx);
        }
    }

    private final class Registration implements NsdManager.RegistrationListener {
        final NsdManager manager;
        boolean unregistered;

        Registration(NsdManager m) { manager = m; }

        void stop() {
            synchronized (this) {
                if (unregistered) return;
                unregistered = true;
            }
            try { manager.unregisterService(this); } catch (RuntimeException ignored) {}
        }

        @Override public void onServiceRegistered(NsdServiceInfo serviceInfo) {
            if (registration != this) {
                stop();
            }
        }

        @Override public void onRegistrationFailed(NsdServiceInfo serviceInfo, int errorCode) {
            synchronized (this) { unregistered = true; }
            if (registration == this) {
                requestFailed = true;
                updateSnapshot();
            }
        }

        @Override public void onServiceUnregistered(NsdServiceInfo serviceInfo) {}
        @Override public void onUnregistrationFailed(NsdServiceInfo serviceInfo, int errorCode) {}
    }

    private static boolean isPrivateIpv4(InetAddress addr) {
        if (!(addr instanceof Inet4Address)) return false;
        byte[] b = addr.getAddress();
        int a = b[0] & 0xFF;
        int c = b[1] & 0xFF;
        return a == 10
                || (a == 172 && c >= 16 && c <= 31)
                || (a == 192 && c == 168);
    }

    private static boolean isLanIpv4(InetAddress addr) {
        if (!(addr instanceof Inet4Address)) return false;
        if (isPrivateIpv4(addr)) return true;
        byte[] b = addr.getAddress();
        return (b[0] & 0xFF) == 169 && (b[1] & 0xFF) == 254;
    }

    private static List<Inet4Address> collectLanIpv4s(List<InetAddress> raw) {
        List<Inet4Address> priv = new ArrayList<>();
        List<Inet4Address> linkLocal = new ArrayList<>();
        if (raw == null) return priv;
        for (InetAddress addr : raw) {
            if (!isLanIpv4(addr)) continue;
            Inet4Address v4 = (Inet4Address) addr;
            List<Inet4Address> bucket = isPrivateIpv4(v4) ? priv : linkLocal;
            if (!bucket.contains(v4)) {
                bucket.add(v4);
            }
        }
        priv.addAll(linkLocal);
        return priv;
    }

    private static final class Api34 {
        static NsdManager.ServiceInfoCallback createCallback(NsdServiceInfo info, Search owner) {
            return new NsdManager.ServiceInfoCallback() {
                @Override public void onServiceInfoCallbackRegistrationFailed(int errorCode) {
                    owner.removeCallback(info.getServiceName());
                }

                @Override public void onServiceUpdated(NsdServiceInfo resolved) {
                    owner.recordResolved(resolved, resolved.getHostAddresses());
                }

                @Override public void onServiceLost() {
                    owner.removeService(info.getServiceName());
                }

                @Override public void onServiceInfoCallbackUnregistered() {}
            };
        }

        static void register(NsdManager manager, NsdServiceInfo info, Object callback) {
            if (callback instanceof NsdManager.ServiceInfoCallback) {
                manager.registerServiceInfoCallback(
                        info, Runnable::run, (NsdManager.ServiceInfoCallback) callback);
            }
        }

        static void unregister(NsdManager manager, Object callback) {
            if (callback instanceof NsdManager.ServiceInfoCallback) {
                try {
                    manager.unregisterServiceInfoCallback((NsdManager.ServiceInfoCallback) callback);
                } catch (RuntimeException ignored) {}
            }
        }
    }

    private final class Search implements NsdManager.DiscoveryListener {
        final NsdManager manager;
        final HashMap<String, JSONObject> results = new HashMap<>();
        final HashMap<String, Object> infoCallbacks = new HashMap<>();
        final ArrayDeque<NsdServiceInfo> queue = new ArrayDeque<>();
        boolean busy;

        Search(NsdManager m) { manager = m; }

        void stop() {
            synchronized (this) {
                if (Build.VERSION.SDK_INT >= 34) {
                    for (Object cb : infoCallbacks.values()) {
                        Api34.unregister(manager, cb);
                    }
                    infoCallbacks.clear();
                }
                queue.clear();
                results.clear();
            }
            try { manager.stopServiceDiscovery(this); } catch (RuntimeException ignored) {}
        }

        public void onDiscoveryStarted(String t) {}
        public void onDiscoveryStopped(String t) {}
        public void onStopDiscoveryFailed(String t, int error) {}
        public void onStartDiscoveryFailed(String t, int error) {
            if (search == this) {
                browseFailed = true;
                updateSnapshot();
            }
        }

        void removeCallback(String name) {
            if (name == null) return;
            Object cb;
            synchronized (this) {
                cb = infoCallbacks.remove(name);
            }
            if (cb != null && Build.VERSION.SDK_INT >= 34) {
                Api34.unregister(manager, cb);
            }
        }

        void removeService(String name) {
            if (name == null) return;
            synchronized (this) {
                Iterator<NsdServiceInfo> it = queue.iterator();
                while (it.hasNext()) {
                    if (name.equals(it.next().getServiceName())) {
                        it.remove();
                    }
                }
                results.remove(name);
                if (search == this) {
                    browseJson = new JSONArray(results.values()).toString();
                    updateSnapshot();
                }
            }
            removeCallback(name);
        }

        public void onServiceLost(NsdServiceInfo info) {
            removeService(info.getServiceName());
        }

        public void onServiceFound(NsdServiceInfo info) {
            if (search != this) return;
            String name = info.getServiceName();
            if (name == null) return;
            if (Build.VERSION.SDK_INT >= 34) {
                synchronized (this) {
                    if (infoCallbacks.containsKey(name) || infoCallbacks.size() >= 32 || results.size() >= 32) {
                        return;
                    }
                    Object cb = Api34.createCallback(info, this);
                    infoCallbacks.put(name, cb);
                    try {
                        Api34.register(manager, info, cb);
                    } catch (RuntimeException ignored) {
                        infoCallbacks.remove(name, cb);
                    }
                }
                return;
            }
            synchronized (this) {
                if (queue.size() >= 32 || results.size() >= 32) return;
                queue.add(info);
            }
            resolveNext();
        }

        void recordResolved(NsdServiceInfo info, List<InetAddress> addresses) {
            if (search != this || info == null) return;
            int port = info.getPort();
            if (port < 1024 || port > 65535) return;
            Map<String, byte[]> attrs = info.getAttributes();
            byte[] key = attrs != null ? attrs.get("lobby") : null;
            if (key == null) return;
            List<Inet4Address> ipv4s = collectLanIpv4s(addresses);
            if (ipv4s.isEmpty()) return;
            String serviceName = info.getServiceName();
            if (serviceName == null) return;
            try {
                JSONObject row = new JSONObject();
                row.put("name", serviceName);
                row.put("addr", ipv4s.get(0).getHostAddress() + ":" + port);
                JSONArray addrs = new JSONArray();
                for (Inet4Address v4 : ipv4s) {
                    addrs.put(v4.getHostAddress());
                }
                row.put("addrs", addrs);
                row.put("lobby", new String(key, StandardCharsets.US_ASCII));
                synchronized (this) {
                    if (search != this) return;
                    if (results.size() < 32 || results.containsKey(serviceName)) {
                        results.put(serviceName, row);
                        browseJson = new JSONArray(results.values()).toString();
                        updateSnapshot();
                    }
                }
            } catch (JSONException ignored) {}
        }

        // Legacy NSD (API < 34) allows one outstanding resolve at a time.
        @SuppressWarnings("deprecation")
        void resolveNext() {
            NsdServiceInfo next;
            synchronized (this) {
                if (search != this || busy || queue.isEmpty()) return;
                busy = true;
                next = queue.remove();
            }
            try {
                manager.resolveService(next, new NsdManager.ResolveListener() {
                    public void onResolveFailed(NsdServiceInfo info, int error) {
                        synchronized (Search.this) { busy = false; }
                        resolveNext();
                    }
                    public void onServiceResolved(NsdServiceInfo info) {
                        try {
                            if (search != Search.this) return;
                            InetAddress host = info != null ? info.getHost() : null;
                            if (host != null) {
                                List<InetAddress> list = new ArrayList<>(1);
                                list.add(host);
                                recordResolved(info, list);
                            }
                        } catch (RuntimeException ignored) {
                        } finally {
                            synchronized (Search.this) { busy = false; }
                            resolveNext();
                        }
                    }
                });
            } catch (RuntimeException e) {
                synchronized (this) { busy = false; }
                if (search == this) {
                    browseFailed = true;
                    updateSnapshot();
                }
            }
        }
    }
}
