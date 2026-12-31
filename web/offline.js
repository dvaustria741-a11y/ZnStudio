// Loading the normal editor never installs a service worker or downloads a second copy.
(() => {
  const mode = new URLSearchParams(location.search).get("offline");
  if (mode !== "1" && mode !== "0") return;
  window.addEventListener("load", async () => {
    const notice = document.createElement("output");
    notice.setAttribute("role", "status");
    notice.style.cssText = "position:fixed;bottom:24px;left:50%;transform:translateX(-50%);padding:10px 16px;border-radius:8px;background:#252932;color:white;font:14px system-ui;z-index:2147483647";
    document.body.appendChild(notice);
    try {
      if (!("serviceWorker" in navigator)) {
        notice.textContent = "Offline editing requires a supported HTTPS browser.";
        return;
      }
      if (mode === "0") {
        const registration = await navigator.serviceWorker.getRegistration("./");
        const worker = registration?.active || registration?.waiting || registration?.installing;
        if (worker?.scriptURL === new URL("./offline-worker.js", location.href).href) {
          await registration.unregister();
        }
        for (const key of await caches.keys()) {
          if (key.startsWith("rustudio-offline-shell-v1-")) await caches.delete(key);
        }
        notice.textContent = "Offline editor removed.";
      } else {
        notice.textContent = "Saving the editor for offline use…";
        const reg = await navigator.serviceWorker.register("./offline-worker.js", { updateViaCache: "none" });
        const incoming = reg.installing || reg.waiting;
        if (incoming && incoming.state !== "activated") {
          await new Promise((resolve, reject) => {
            const timer = setTimeout(() => reject(new Error("Worker activation timed out")), 30_000);
            const onChange = () => {
              if (incoming.state === "activated") {
                clearTimeout(timer);
                incoming.removeEventListener("statechange", onChange);
                resolve();
              } else if (incoming.state === "redundant") {
                clearTimeout(timer);
                incoming.removeEventListener("statechange", onChange);
                resolve();
              }
            };
            incoming.addEventListener("statechange", onChange);
          });
        }
        const registration = await navigator.serviceWorker.ready;
        const worker = reg.active || registration.active;
        const channel = new MessageChannel();
        let ok;
        try {
          ok = await new Promise((resolve, reject) => {
            const timer = setTimeout(() => reject(new Error("Offline setup timed out")), 90_000);
            channel.port1.onmessage = event => {
              clearTimeout(timer);
              resolve(event.data);
            };
            channel.port1.onmessageerror = () => {
              clearTimeout(timer);
              reject(new Error("Offline worker message error"));
            };
            worker.postMessage("save-shell", [channel.port2]);
          });
        } finally {
          channel.port1.close();
        }
        if (!ok) throw new Error("Incomplete download");
        notice.textContent = "Offline editor ready. Reopen this site to edit local files.";
      }
    } catch {
      notice.textContent = "Offline setup failed. Check your connection and browser storage.";
    } finally {
      setTimeout(() => notice.remove(), 8000);
    }
  }, { once: true });
})();
