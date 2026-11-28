// ClipSync website. Progressive enhancement only: every link works without JS.
(() => {
  const REPO = "Nitesh000/clipsync";

  // Copy buttons: <button class="copy" data-copy="text">
  document.querySelectorAll(".copy[data-copy]").forEach((btn) => {
    btn.addEventListener("click", async () => {
      try {
        await navigator.clipboard.writeText(btn.dataset.copy);
        const label = btn.textContent;
        btn.textContent = "Copied";
        btn.classList.add("done");
        setTimeout(() => { btn.textContent = label; btn.classList.remove("done"); }, 1600);
      } catch {
        /* clipboard blocked: the command is still selectable */
      }
    });
  });

  // Point download buttons at the newest release of each app. Mac releases
  // are tagged vX.Y.Z and Android ones android-vX.Y.Z in the same repo, so
  // /releases/latest can't tell them apart. Falls back to the releases page.
  const targets = {
    mac: { tag: /^v\d/, asset: /_universal\.dmg$/ },
    android: { tag: /^android-v\d/, asset: /\.apk$/ },
  };
  const links = document.querySelectorAll("[data-release]");
  const versions = document.querySelectorAll("[data-release-version]");
  if (!links.length && !versions.length) return;

  fetch(`https://api.github.com/repos/${REPO}/releases?per_page=30`, {
    headers: { Accept: "application/vnd.github+json" },
  })
    .then((r) => (r.ok ? r.json() : []))
    .then((releases) => {
      for (const [kind, t] of Object.entries(targets)) {
        const rel = releases.find((r) => !r.draft && !r.prerelease && t.tag.test(r.tag_name));
        if (!rel) continue;
        const asset = (rel.assets || []).find((a) => t.asset.test(a.name));
        const version = rel.tag_name.replace(/^(android-)?v/, "");
        links.forEach((a) => {
          if (a.dataset.release === kind && asset) a.href = asset.browser_download_url;
        });
        versions.forEach((el) => {
          if (el.dataset.releaseVersion === kind) el.textContent = `Version ${version}`;
        });
      }
    })
    .catch(() => {});
})();
