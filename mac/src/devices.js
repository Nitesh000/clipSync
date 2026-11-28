import { invoke, onCore, h, confirmButton } from "./common.js";

const $ = (id) => document.getElementById(id);
const PLATFORMS = { android: "Android", ios: "iPhone", macos: "Mac" };
const FEATURES = { clipboard: "Clipboard", files: "Files", fastlane: "Fast transfer", notify: "Notifications" };
let editing = null; // id being renamed ("self" for this Mac)

function renameRow(current, save) {
  const input = h("input", { type: "text", value: current });
  const done = async (ok) => {
    editing = null;
    if (ok && input.value.trim() && input.value.trim() !== current) {
      try { await save(input.value.trim()); } catch (e) { alert(e); }
    }
    render();
  };
  input.addEventListener("keydown", (e) => {
    if (e.key === "Enter") done(true);
    if (e.key === "Escape") done(false);
  });
  input.addEventListener("blur", () => done(true));
  setTimeout(() => { input.focus(); input.select(); });
  return input;
}

async function render() {
  if (editing) return; // don't clobber an open text field
  const v = await invoke("devices");

  $("self").replaceChildren(
    h("div", { class: "grow" }, h("div", { class: "name" }, v.name), h("div", { class: "small muted" }, "The name your devices see")),
    h("button", { onclick: () => { editing = "self"; $("self").replaceChildren(renameRow(v.name, (n) => invoke("rename_self", { name: n }))); } }, "Rename"),
  );
  $("addrs").textContent = v.addresses.join(" or ") || "(this Mac is offline)";

  const list = $("devices");
  if (!v.devices.length) {
    list.replaceChildren(h("div", { class: "empty" }, "No devices yet. Choose Pair New Device… in the ClipSync menu to add your phone."));
    return;
  }
  list.replaceChildren(...v.devices.map((d) => {
    const row = h("div", { class: "row" });
    const info = h("div", { class: "grow" },
      h("div", { class: "name" }, d.name),
      h("div", { class: "small muted" },
        d.connected ? "Connected" : "Not connected", " · ", PLATFORMS[d.platform] ?? d.platform),
      d.activePlugins.length ? h("div", { style: "margin-top:4px;display:flex;gap:4px;flex-wrap:wrap" },
        d.activePlugins.map((p) => h("span", { class: "chip" }, FEATURES[p] ?? p))) : null,
    );
    const rename = h("button", { onclick: () => {
      editing = d.id;
      info.replaceChildren(renameRow(d.name, (n) => invoke("rename_device", { id: d.id, name: n })));
    } }, "Rename");
    const send = h("button", { disabled: !d.connected, onclick: () => invoke("pick_files", { peer: d.id }) }, "Send…");
    const unpair = confirmButton("Unpair", async () => { await invoke("unpair", { id: d.id }); render(); });
    row.append(h("span", { class: "dot" + (d.connected ? " on" : "") }), info, send, rename, unpair);
    return row;
  }));
}

onCore((e) => { if (e.kind === "peersChanged") render(); });
render();
