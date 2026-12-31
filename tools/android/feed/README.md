# Android release feed

The web host checks the latest stable GitHub release every five minutes.
Publish a new stable version with all three APKs attached. Each filename must
match `rustudio-<version>-<abi>.apk`. Missing files, failed checks and network
errors leave the previous manifest in place. The next run retries. Replacing
assets on an existing tag will not update the feed. Publish a higher version
with a higher Android version code.

The service reads public GitHub metadata without credentials. It downloads
APKs only for a newer version, verifies their sizes, GitHub digests, package
metadata and pinned signing certificate, then atomically replaces
`/opt/rustudio-web/android/latest.json`. Update the certificate pin only after
independently verifying an intentional signing key change.

## Install or update on the web host

Run from this directory as root. The existing manifest must be readable and
its directory writable by the rustudio account.

```sh
apt-get install --no-install-recommends python3 aapt apksigner ca-certificates
install -D -m 644 sync.py /usr/local/lib/rustudio/android-feed.py
install -m 644 rustudio-android-feed.{service,timer} /etc/systemd/system/
systemctl daemon-reload
systemctl enable --now rustudio-android-feed.timer
systemctl start rustudio-android-feed.service
```

## Check operation

```sh
systemctl list-timers rustudio-android-feed.timer
journalctl -u rustudio-android-feed.service -n 20 --no-pager
curl -fsSL https://web.rustudio.org/android/latest.json
```

Run `python3 -B test_sync.py` locally for offline tests. To exercise a real
upgrade without changing production, run `python3 -I sync.py /path/to/copy.json`
against a **copy** of an older manifest. Stop the timer and service before
manually rolling back a release, or the next check will offer it again.
