# Team Create

Rustudio includes a Team Create client (`crates/rustudio-net`) for opening and collaborating on live Roblox cloud places with a signed-in Roblox account.

## Overview

- **Transport & session (`crates/rustudio-net/src/live.rs`, `handshake.rs`, `sessioncrypto.rs`)**: connects to the Team Create session endpoint returned by Roblox's join flow, negotiates the encrypted session transport, and maintains keepalive heartbeats (including background keepalive on mobile).
- **Replication (`crates/rustudio-net/src/replicator.rs`, `writer.rs`, `model.rs`)**: decodes initial join data, streaming chunks, instance creation/deletion, property and attribute updates, and terrain edits into the open document, and serializes local edits back to the session.
- **Collaborator presence (`src/collaborate_ui.rs`)**: tracks active collaborators, selection highlights, and collaborator cameras in the viewport and Explorer.
- **Drafts & script collaboration**: supports collaborative script editing and local draft commit/discard workflows (also exposed through MCP tools `team_create_status`, `team_create_commit_drafts`, `team_create_discard_drafts`, and `team_create_wait`).
- **Read-Only (Safe) mode**: optional mode in settings and MCP that allows inspecting a live Team Create session without sending outgoing edits.

## Usage

1. Sign in via the account menu in the top-right corner (see [AUTH.md](AUTH.md)).
2. Open a Team Create-enabled place from the Start Page or **File > Open from Roblox**.
3. Use the Collaborate panel to see connected editors and jump to a collaborator's camera.
