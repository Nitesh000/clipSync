import { invoke, onCore, listen, h, switchEl } from "./common.js";

const $ = (id) => document.getElementById(id);

async function renderPlugins() {
  const plugins = await invoke("plugins");
  $("plugins").replaceChildren(...plugins.map((p) => h("div", { class: "row" },
    h("div", { class: "grow" },
      h("div", { class: "name" }, p.title, p.builtin ? null : [" ", h("span", { class: "chip" }, "Extension")]),
      p.description ? h("div", { class: "small muted" }, p.description) : null,
      h("div", { class: "small err", id: `err-${p.id}` }),
    ),
    switchEl(p.enabled, async (on, input) => {
      try {
        await invoke("set_plugin", { id: p.id, enabled: on });
      } catch (e) {
        input.checked = !on;
        $(`err-${p.id}`).textContent = String(e);
      }
    }),
  )));
}

async function renderSettings() {
  const s = await invoke("settings");
  $("auto-accept").replaceChildren(switchEl(s.filesAutoAccept, (on) => invoke("set_setting", { key: "filesAutoAccept", value: on })));
  $("fast").replaceChildren(switchEl(s.fastTransfer, async (on, input) => {
    try { await invoke("set_plugin", { id: "fastlane", enabled: on }); $("err-fast").textContent = ""; }
    catch (e) { input.checked = !on; $("err-fast").textContent = String(e); }
  }));
  $("login").replaceChildren(switchEl(s.launchAtLogin, (on) => invoke("set_setting", { key: "launchAtLogin", value: on })));
  $("download-dir").textContent = s.downloadDir;
}

invoke("about").then((a) => { $("version").textContent = `Version ${a.version}`; });
document.querySelectorAll("[data-link]").forEach((b) => b.addEventListener("click", () => invoke("open_link", { which: b.dataset.link })));
$("open-plugins").addEventListener("click", () => invoke("open_plugins_folder"));
$("choose-dir").addEventListener("click", () => invoke("choose_download_dir"));
listen("settings-changed", renderSettings);
onCore((e) => { if (e.kind === "pluginsChanged") { renderPlugins(); renderSettings(); } });
// Rescan when you come back from Finder after dropping a plugin folder in.
window.addEventListener("focus", renderPlugins);
renderPlugins();
renderSettings();
