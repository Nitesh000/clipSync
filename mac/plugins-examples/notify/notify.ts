// `notify` v1: mirror phone notifications on the Mac.
//   notify.posted  {key, app, title, text, ts}
//   notify.removed {key}
import { run, type Peer } from "./clipsync.ts";

interface Posted {
  key: string;
  app?: string;
  title?: string;
  text?: string;
  ts?: number;
}

const seen = new Map<string, number>(); // key → ts, to skip duplicate updates
let muted = false;

const host = run({
  attach(peers) {
    host.log(`notify plugin attached; ${peers.length} peer(s) connected`);
  },
  async message(peer: Peer, type: string, body: Posted) {
    if (type === "removed") {
      seen.delete(body.key);
      return;
    }
    if (type !== "posted" || muted) return;
    if (seen.get(body.key) === body.ts) return;
    seen.set(body.key, body.ts ?? 0);
    if (seen.size > 500) seen.delete(seen.keys().next().value!);
    const title = [body.app, body.title].filter(Boolean).join(" · ") || peer.name;
    await host.notify(title, body.text ?? "");
  },
  command(cmd, args) {
    if (cmd === "mute") muted = Boolean(args?.on ?? true);
    if (cmd === "status" || cmd === "mute") return { muted, tracked: seen.size };
    throw new Error(`unknown command ${cmd}`);
  },
});
