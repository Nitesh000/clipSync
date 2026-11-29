import { invoke, onCore, h, fmtBytes } from "./common.js";

const $ = (id) => document.getElementById(id);
// streamId (or batch id) → record from the files plugin: {name, direction, peer, bytes, total, startedAt, ok?, detail?, finishedAt?}.
// A folder or multi-file send is one record with batch: true, files, filesDone, filesFailed and current (the file in flight).
const transfers = new Map();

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

const send = (paths) => invoke("send_files", { paths, peer: $("target").value || null }).catch((e) => alert(e));

// Drag & drop gives real file paths through Tauri's webview API.
window.__TAURI__.webview.getCurrentWebview().onDragDropEvent((e) => {
  const t = e.payload.type;
  $("zone").classList.toggle("over", t === "enter" || t === "over");
  if (t === "drop" && e.payload.paths.length) send(e.payload.paths);
});
$("choose").addEventListener("click", () => invoke("pick_files", { peer: $("target").value || null }));

const filesWord = (n) => (n === 1 ? "1 file" : `${n.toLocaleString()} files`);

function render() {
  const list = $("transfers");
  if (!transfers.size) return;
  const rows = [...transfers.entries()].reverse().slice(0, 30).map(([id, t]) => {
    const pct = t.total ? t.bytes / t.total : 0;
    const arrow = (t.direction === "out" ? "↑" : "↓") + (t.batch ? " 📁" : "");
    let status;
    if (t.ok === true) status = t.direction === "in" ? h("button", { class: "link", onclick: () => invoke("reveal", { path: t.detail?.path }) }, "Show in Finder") : h("span", { class: "small muted" }, "Sent");
    else if (t.ok === false && t.batch && t.detail?.path) status = h("button", { class: "link", onclick: () => invoke("reveal", { path: t.detail.path }) }, "Show in Finder");
    else if (t.ok === false && t.batch) status = h("span", { class: "small err" }, t.detail?.error === "Cancelled" ? "Cancelled" : "Stopped");
    else if (t.ok === false) status = h("span", { class: "small err", title: t.detail?.error ?? "" }, t.detail?.error ?? "Didn’t finish");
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
      t.batch ? batchLine(t) : null,
      h("div", { class: "small muted" }, `${t.peer ?? ""} · ${fmtBytes(t.bytes)} of ${fmtBytes(t.total)}${t.ok == null ? pctText + speed : (t.ok ? speed : "")}`),
    );
  });
  list.replaceChildren(...rows);
}

/** "12 of 120 files · now: IMG_0042.jpg", or how a finished batch went. */
function batchLine(t) {
  let text = `${(t.filesDone ?? 0).toLocaleString()} of ${filesWord(t.files ?? 0)}`;
  if (t.ok == null && t.current) text += ` · ${t.current}`;
  if (t.ok === false && t.detail?.error && t.detail.error !== "Cancelled") text = t.detail.error;
  else if (t.filesFailed) text += ` · ${t.filesFailed} not sent`;
  return h("div", { class: "small muted name", style: "font-weight:400" }, text);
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
