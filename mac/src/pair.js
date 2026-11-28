import { invoke, onCore } from "./common.js";

const $ = (id) => document.getElementById(id);
let expiresAt = 0;
let timer;

async function start() {
  const p = await invoke("start_pairing");
  $("qr").innerHTML = p.svg; // generated locally by the qrcode crate
  $("qr").classList.remove("expired");
  $("renew").hidden = true;
  $("addresses").textContent = p.addresses.join("\n") || "This Mac isn’t connected to a network.";
  $("addresses").style.whiteSpace = "pre";
  expiresAt = p.expiresAt;
  clearInterval(timer);
  timer = setInterval(tick, 250);
  tick();
}

function tick() {
  const left = Math.max(0, Math.round((expiresAt - Date.now()) / 1000));
  if (left === 0) {
    clearInterval(timer);
    $("countdown").textContent = "This code has expired.";
    $("qr").classList.add("expired");
    $("renew").hidden = false;
    return;
  }
  $("countdown").textContent = `Code expires in ${Math.floor(left / 60)}:${String(left % 60).padStart(2, "0")}`;
}

onCore((e) => {
  if (e.kind !== "pairingFinished") return;
  clearInterval(timer);
  $("waiting").hidden = true;
  $("result").hidden = false;
  if (e.ok) {
    $("result-title").textContent = `Paired with ${e.name}`;
    $("result-text").textContent = "From now on it connects automatically whenever you’re on the same Wi-Fi.";
    setTimeout(() => window.close(), 2500);
  } else {
    $("done").textContent = "✕";
    $("done").style.color = "var(--danger)";
    $("result-title").textContent = "Pairing declined";
    $("result-text").textContent = "Nothing was paired. You can try again from the ClipSync menu.";
  }
});

$("renew").addEventListener("click", start);
window.addEventListener("beforeunload", () => invoke("cancel_pairing"));
start();
