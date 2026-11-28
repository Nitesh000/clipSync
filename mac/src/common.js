// Shared helpers. `window.__TAURI__` exists because withGlobalTauri = true.
export const invoke = (cmd, args) => window.__TAURI__.core.invoke(cmd, args);
export const listen = (event, fn) => window.__TAURI__.event.listen(event, (e) => fn(e.payload));

/** Listen to core events: {kind: "peersChanged" | "pluginsChanged" | "pairingFinished" | "plugin" | "hint", ...} */
export const onCore = (fn) => listen("core", fn);

export function h(tag, attrs = {}, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else if (k === "class") el.className = v;
    else if (v === true) el.setAttribute(k, "");
    else if (v !== false && v != null) el.setAttribute(k, v);
  }
  for (const c of children.flat()) if (c != null) el.append(c);
  return el;
}

export function fmtBytes(n) {
  const u = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1000 && i < u.length - 1) { n /= 1000; i++; }
  return i ? `${n.toFixed(1)} ${u[i]}` : `${n} B`;
}

/** A button that asks "Sure?" on the first click. */
export function confirmButton(label, onConfirm, cls = "danger") {
  const b = h("button", { class: cls }, label);
  let armed = false, t;
  b.addEventListener("click", () => {
    if (armed) { clearTimeout(t); onConfirm(); return; }
    armed = true; b.textContent = "Confirm?";
    t = setTimeout(() => { armed = false; b.textContent = label; }, 3000);
  });
  return b;
}

export function switchEl(checked, onChange) {
  const input = h("input", { type: "checkbox" });
  input.checked = checked;
  input.addEventListener("change", () => onChange(input.checked, input));
  return h("label", { class: "switch" }, input, h("span"));
}
