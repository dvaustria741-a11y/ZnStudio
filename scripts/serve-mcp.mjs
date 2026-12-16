#!/usr/bin/env node
// The tunnel router sends MCP HTTP, discovery, OAuth and WebSocket traffic
// directly here. No dependency on the web process or its release directory.
import http from "node:http";
import { createMcpRelay } from "./mcp-relay.mjs";

const relay = createMcpRelay({ publicOrigin: process.env.MCP_PUBLIC_ORIGIN });
const server = http.createServer(relay.serveHttp);
server.on("upgrade", (req, socket, head) => {
  if (!relay.handleUpgrade(req, socket, head)) socket.destroy();
});
server.listen(Number(process.env.PORT || 8090), "127.0.0.1", () => {
  console.log(`[rustudio-mcp] listening on 127.0.0.1:${server.address().port}`);
});

function shutdown() {
  relay.close();
  server.close(() => process.exit(0));
  setTimeout(() => process.exit(0), 2000).unref();
}
process.once("SIGTERM", shutdown);
process.once("SIGINT", shutdown);
