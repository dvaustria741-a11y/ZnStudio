These four fragments are Studio 0.751.0.7511598 (`version-f4c79f07a7ec40d0`)
build-specific protocol data.

Source binary SHA-256:
01ac6462a320e99ea784982333613c8a48473e2f6000a5a93bf5d1098f146cc3

- studio_0751_sync_head.bin (1745 bytes): packet 0x90 header, protocol version
  36, Luau bytecode range 3..=14, and all 56 synchronized flag names; stops
  before the player JSON length.
- studio_0751_sync_tail.bin (24 bytes): six build-specific u32 values emitted
  by Studio 0.751's 0x90 builder.
- studio_0751_ticket_middle.bin (87 bytes): version/build/platform metadata
  between the client ticket and the SessionId JSON length.
- studio_0751_ticket_tail.bin (4 bytes): packet 0x8a trailer (`00 00 00 40`).

Extraction excludes user IDs, both JSON objects, tickets, cookies, keys,
shared-string cache hashes, and all other captured messages. Per-session
values are built from the authenticated matchmaker response in live.rs.
The TLS private capability mask in transport.rs must match this protocol build.
