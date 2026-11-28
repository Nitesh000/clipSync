// Minimal ClipSync external-plugin SDK: newline-delimited JSON-RPC 2.0 on
// stdin/stdout. Copy this file into your plugin. Log to stderr only:
// stdout is the protocol channel.
import { createInterface } from "node:readline";

export interface Peer {
  id: string;
  name: string;
  platform: string;
  conn: number;
}

type Json = null | boolean | number | string | Json[] | { [k: string]: Json };

export interface Handlers {
  attach?(peers: Peer[]): void | Promise<void>;
  peerConnected?(peer: Peer): void | Promise<void>;
  peerDisconnected?(peer: Peer): void | Promise<void>;
  message?(peer: Peer, type: string, body: any): void | Promise<void>;
  /** Local commands from `clipsync call plugin.command {id, cmd, args}`. */
  command?(cmd: string, args: any): Json | Promise<Json>;
  detach?(): void | Promise<void>;
}

export interface Host {
  send(peer: Peer | string, type: string, body: Json): Promise<unknown>;
  sendFile(path: string, peer?: Peer | string): Promise<unknown>;
  notify(title: string, body: string): Promise<unknown>;
  peers(): Promise<Peer[]>;
  log(...args: unknown[]): void;
}

export function run(h: Handlers): Host {
  let nextId = 1;
  const pending = new Map<number, { ok: (v: unknown) => void; err: (e: Error) => void }>();
  const write = (msg: object) => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...msg }) + "\n");
  const request = (method: string, params: object) =>
    new Promise((ok, err) => {
      const id = nextId++;
      pending.set(id, { ok, err });
      write({ id, method, params });
    });
  const peerId = (p: Peer | string) => (typeof p === "string" ? p : p.id);

  const host: Host = {
    send: (peer, type, body) => request("send", { peer: peerId(peer), type, body }),
    sendFile: (path, peer) => request("sendFile", peer ? { path, peer: peerId(peer) } : { path }),
    notify: (title, body) => request("notify", { title, body }),
    peers: () => request("peers", {}) as Promise<Peer[]>,
    log: (...a) => console.error(...a),
  };

  createInterface({ input: process.stdin }).on("line", async (line) => {
    if (!line.trim()) return;
    let msg: any;
    try {
      msg = JSON.parse(line);
    } catch {
      return;
    }
    if (msg.method === undefined) {
      const p = pending.get(msg.id);
      if (!p) return;
      pending.delete(msg.id);
      msg.error ? p.err(new Error(msg.error.message)) : p.ok(msg.result);
      return;
    }
    const q = msg.params ?? {};
    try {
      switch (msg.method) {
        case "attach": await h.attach?.(q.peers ?? []); break;
        case "peerConnected": await h.peerConnected?.(q.peer); break;
        case "peerDisconnected": await h.peerDisconnected?.(q.peer); break;
        case "message": await h.message?.(q.peer, q.type, q.body); break;
        case "detach": await h.detach?.(); process.exit(0);
        case "command": {
          const result = (await h.command?.(q.cmd, q.args)) ?? null;
          write({ id: msg.id, result });
          break;
        }
      }
    } catch (e) {
      if (msg.id !== undefined) write({ id: msg.id, error: { code: -32000, message: String(e) } });
      else host.log(`clipsync plugin: ${msg.method} failed:`, e);
    }
  });
  process.stdin.on("end", () => process.exit(0));
  return host;
}
