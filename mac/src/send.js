// "Send to…" picker, like AirDrop: what's being sent on top, then the paired
// devices. Picking one sends to it and switches to the Transfers window.
import { invoke, listen, onCore, h, fmtBytes } from "./common.js";

const $ = (id) => document.getElementById(id);
const PLATFORMS = { android: "Android", ios: "iPhone", macos: "Mac" };
let summary = null; // {label, files, bytes, hasFolder, error}
let sending = null; // device id being sent to

const svg = (body, size) => {
  const el = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  el.setAttribute("viewBox", "0 0 24 24");
  el.setAttribute("width", size);
  el.setAttribute("height", size);
  el.setAttribute("fill", "none");
  el.setAttribute("stroke", "currentColor");
  el.setAttribute("stroke-width", "1.6");
  el.setAttribute("stroke-linecap", "round");
  el.setAttribute("stroke-linejoin", "round");
  el.innerHTML = body;
  return el;
};
const ICONS = {
  folder: '<path d="M3 7.5A1.5 1.5 0 0 1 4.5 6h4l2 2h9A1.5 1.5 0 0 1 21 9.5v8A1.5 1.5 0 0 1 19.5 19h-15A1.5 1.5 0 0 1 3 17.5z"/>',
  file: '<path d="M14 3H7.5A1.5 1.5 0 0 0 6 4.5v15A1.5 1.5 0 0 0 7.5 21h9a1.5 1.5 0 0 0 1.5-1.5V7z"/><path d="M14 3v4h4"/>',
  files: '<path d="M15 3H9.5A1.5 1.5 0 0 0 8 4.5v12A1.5 1.5 0 0 0 9.5 18h8a1.5 1.5 0 0 0 1.5-1.5V7z"/><path d="M15 3v4h4"/><path d="M5 7v12.5A1.5 1.5 0 0 0 6.5 21H15"/>',
  phone: '<rect x="7" y="2.5" width="10" height="19" rx="2.2"/><path d="M11 18.5h2"/>',
  mac: '<rect x="3.5" y="4.5" width="17" height="11.5" rx="1.5"/><path d="M2 19.5h20"/>',
};

function renderWhat() {
  const s = summary;
  const icon = !s ? "file" : s.hasFolder ? "folder" : s.files > 1 ? "files" : "file";
  const sub = !s ? "Counting…" : s.error ? "Can’t be sent" : `${s.files === 1 ? "1 file" : `${s.files.toLocaleString()} files`} · ${fmtBytes(s.bytes)}`;
  $("what").replaceChildren(
    svg(ICONS[icon], 34),
    h("div", { class: "grow" }, h("div", { class: "name" }, s?.label ?? "…"), h("div", { class: "small muted" }, sub)),
  );
  $("error").hidden = !s?.error;
  $("error").textContent = s?.error ?? "";
}

async function renderDevices() {
  const v = await invoke("devices");
  const ready = (d) => d.connected && d.activePlugins.includes("files");
  const list = [...v.devices].sort((a, b) => ready(b) - ready(a) || a.name.localeCompare(b.name));
  const box = $("devices");
  if (!list.length) {
    box.replaceChildren(h("div", { class: "note" },
      h("p", {}, "No devices paired yet."),
      h("button", { class: "primary", onclick: () => invoke("show_window", { label: "pair" }) }, "Pair a Device…")));
    $("hint").textContent = "";
    return;
  }
  const blocked = !summary || !!summary.error || sending != null;
  box.replaceChildren(...list.map((d) => {
    const state = sending === d.id ? "Sending…"
      : ready(d) ? PLATFORMS[d.platform] ?? "Connected"
      : d.connected ? "Files is off"
      : "Not connected";
    const b = h("button", {
      class: "device" + (sending === d.id ? " sending" : ""),
      title: `${d.name} · ${d.connected ? "Connected" : "Not connected"}`,
      onclick: () => send(d),
    },
      h("div", { class: "avatar" }, svg(d.platform === "macos" ? ICONS.mac : ICONS.phone, 28)),
      h("div", { class: "dname" }, d.name),
      h("div", { class: "state" }, state));
    b.disabled = !ready(d) || blocked;
    return b;
  }));
  $("hint").textContent = list.some(ready) ? "" : "Open ClipSync on your phone, on the same Wi-Fi as this Mac.";
}

async function send(d) {
  sending = d.id;
  renderDevices();
  try {
    await invoke("send_share", { peer: d.id }); // closes this window
  } catch (e) {
    sending = null;
    $("error").hidden = false;
    $("error").textContent = String(e);
    renderDevices();
  }
}

async function load() {
  summary = null;
  sending = null;
  renderWhat();
  renderDevices();
  try {
    summary = await invoke("share_summary");
  } catch (e) {
    summary = { label: "Nothing to send", files: 0, bytes: 0, error: String(e) };
  }
  renderWhat();
  renderDevices();
}

$("cancel").addEventListener("click", () => invoke("cancel_share"));
document.addEventListener("keydown", (e) => { if (e.key === "Escape") invoke("cancel_share"); });
onCore((e) => { if (e.kind === "peersChanged" || e.kind === "pluginsChanged") renderDevices(); });
listen("share-changed", load);
load();
