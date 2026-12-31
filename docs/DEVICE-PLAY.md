# Device Play

Use a native Rustudio build from this branch on both devices. The desktop runs
the server, and the second device runs client scripts, input and rendering.
No publishing or sign-in is required to pair. Cloud assets may require access.

1. On the host computer, open your place and choose **Test → Test on Another Device…**
   (from the **Test** menu bar or the **Test ▾** run-mode dropdown next to Play).
   You can keep editing while the host is discoverable.
2. Join the same network on the other device (phone, tablet, or another PC).
   Open **Devices** at the top of the Start Page, choose **Find computers**,
   and allow local network access. Pick the card for your host computer. Only
   choose a computer you trust.
3. Compare the six digits on both screens. If they match, click **Pair & play**
   on the host computer. This starts the first test immediately.

**Stop** on either screen returns the host to editing and the guest to its
start page. The paired card shows a **Paired** badge and the place beneath the
computer name, using the published experience icon or a preview of the host's 3D
viewport. The preview is sent after approval, refreshes when the place changes,
and lasts until disconnect. Choose that card to play again or click the paired
**Play on …** button on the host. Both use the current place, including unsaved
edits. Cancelling during asset sync returns both devices to the paired state
without disconnecting. Edits during a run do not persist.

Choose **Disconnect** beside **Devices** or use the PC’s disconnect icon to end pairing. Changing places or
losing the connection also ends pairing. After the first successful test, iOS
looks for nearby computers automatically at startup. Tap **Stop searching**
to disable this. Pairing still requires selecting a PC and approving the
code on that PC.

## Troubleshooting

- Stay on the start page while connecting. Allow local network access on iOS.
  Discovery uses DNS-SD on IPv4 (mDNS, UDP 5353). A guest Wi-Fi network that
  isolates devices can prevent pairing. Install the updated builds on both
  ends. On iPhone and iPad, the PC always initiates the pairing and game
  connections; on Android and desktop guests, direct UDP is tried first and
  automatically falls back to host-initiated pairing (`_rustudio-join._udp`)
  if a firewall on the host drops unsolicited inbound UDP. A host firewall
  that permits outbound UDP, replies, and local multicast discovery therefore
  needs no extra inbound game port rules. Both devices must be on the same
  private IPv4 subnet.
- Only one device pairs at a time. If discovery stops, cancel on both ends
  and start again. Keeping the PC editor visible avoids background throttling.
- The host scans the open document for imported media and project
  `rbxasset://` references. The guest requests missing files in compressed
  batches and verifies each digest before writing to temporary storage.
  Leave enough free space for the uncompressed files. Stop keeps the cache
  for the next Play. Disconnect releases it. Limits are 16,384 references,
  32 MiB per file and 4 GiB of unique data. No folders are shared. Arbitrary disk
  paths, strings assembled in scripts and private cloud content aren't
  transferred. Check Output on the PC for skipped files.
- After the initial transfer, the device waits for the game snapshot. The PC
  logs "the device loaded the game" when the guest enters Play. If the
  device reports an incompatible message, update both builds together.

## Implementation and verification

The editor advertises a public lobby via `_rustudio._udp`. Selecting it
on iOS (or after a direct-connect timeout/failure on Android or desktop)
publishes a temporary `_rustudio-join._udp` DNS-SD request for
that lobby. The editor connects back to the device and still runs the game
server. Both sides display a code derived from the connection's TLS exporter.
Only after the editor accepts can the paired connection request a test or
receive project data. Each Play uses a private game invitation sent over
the approved connection. The PC connects to the paired address again
and uses the same networked Play code as the standalone player.

Run the editor and transfer tests with
`cargo test --locked -p rustudio --lib device_play:: -- --test-threads=1`.
Add `--include-ignored` after the separator to test multicast discovery
and, on Linux, run the firewall regression. The Linux test needs unprivileged
user and network namespaces, iproute2, nft and util-linux. It creates
a disposable network with two endpoints and drops unsolicited incoming
unicast packets at the editor. The host machine's rules stay unchanged.

To verify an existing place, set `RUSTUDIO_TEST_MEDIA_PLACE` to the place
path for a local media round trip, or `RUSTUDIO_TEST_DEVICE_PLACE` for two
muted Play runs inside the Linux test network. The latter runs the game's
scripts, so use a trusted place. The tests leave the place file unchanged.
