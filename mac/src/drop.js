import { invoke, onCore, h, fmtBytes } from "./common.js";

const $ = (id) => document.getElementById(id);
const transfers = new Map(); // streamId → record from the files plugin: {name, direction, peer, bytes, total, startedAt, ok?, detail?, finishedAt?}

async function renderTargets() {
  const v = await invoke("devices");
  const connected = v.devices.filter((d) => d.connected && d.activePlugins.includes("files"));
  const sel = $("target");
  const prev = sel.value;
  sel.replaceChildren(
    h("option", { value: "" }, connected.length ? `All connected devices (${connected.length})` : "No device connected yet"),
    ...connected.map((d) => h("option", { value: d.id }, d.name)),
  );
  if ([...sel.options].some((o) => o.value === prev)) sel.value = prev;
}

const send = (paths) => invoke("send_files", { paths, peer: $("target").value || null });

// Drag & drop gives real file paths through Tauri's webview API.
window.__TAURI__.webview.getCurrentWebview().onDragDropEvent((e) => {
  const t = e.payload.type;
  $("zone").classList.toggle("over", t === "enter" || t === "over");
  if (t === "drop" && e.payload.paths.length) send(e.payload.paths);
});
$("choose").addEventListener("click", () => invoke("pick_files", { peer: $("target").value || null }));

function render() {
  const list = $("transfers");
  if (!transfers.size) return;
  const rows = [...transfers.entries()].reverse().slice(0, 30).map(([id, t]) => {
    const pct = t.total ? t.bytes / t.total : 0;
    const arrow = t.direction === "out" ? "↑" : "↓";
    let status;
    if (t.ok === true) status = t.direction === "in" ? h("button", { class: "link", onclick: () => invoke("reveal", { path: t.detail?.path }) }, "Show in Finder") : h("span", { class: "small muted" }, "Sent");
    else if (t.ok === false) status = h("span", { class: "small err" }, t.detail?.error ?? "Didn’t finish");
    else status = h("button", { class: "link", onclick: () => invoke("cancel_transfer", { streamId: id }) }, "Cancel");
    const secs = ((t.finishedAt ?? Date.now()) - t.startedAt) / 1000;
    const rate = secs > 0.3 && t.bytes ? t.bytes / secs : 0;
    const speed = rate ? ` · ${fmtBytes(rate)}/s` : "";
    const pctText = t.total ? ` · ${Math.floor(pct * 100)}%` : "";
    return h("div", { class: "row" },
      h("div", { class: "t-head" },
        h("span", {}, arrow),
        h("div", { class: "grow name" }, t.name),
        status),
      t.ok == null ? h("progress", { max: 1, value: pct }) : null,
      h("div", { class: "small muted" }, `${t.peer ?? ""} · ${fmtBytes(t.bytes)} of ${fmtBytes(t.total)}${t.ok == null ? pctText + speed : (t.ok ? speed : "")}`),
    );
  });
  list.replaceChildren(...rows);
}

onCore((e) => {
  if (e.kind === "peersChanged") renderTargets();
  if (e.kind !== "plugin" || e.plugin !== "files") return;
  // Each event carries the full record, so just keep the latest one.
  const p = e.payload;
  transfers.set(p.streamId, { ...transfers.get(p.streamId), ...p });
  render();
});

// Show what's already running (e.g. opened from a "Receiving…" notification).
invoke("transfers").then((list) => {
  for (const r of list) if (!transfers.has(r.streamId)) transfers.set(r.streamId, r);
  render();
});

renderTargets();
