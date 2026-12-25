(() => {
  "use strict";

  const { invoke } = window.__TAURI__.core;
  const { listen } = window.__TAURI__.event;
  const { getCurrentWindow } = window.__TAURI__.window;

  let state = null;

  function setStatus(message, kind = "") {
    const el = document.getElementById("drop-status");
    el.textContent = message;
    el.className = kind ? `drop-status ${kind}` : "drop-status";
  }

  function renderTargets() {
    const select = document.getElementById("target-select");
    const chooseBtn = document.getElementById("btn-choose-files");
    select.replaceChildren();

    if (!state || state.devices.length === 0) {
      const opt = document.createElement("option");
      opt.value = "";
      opt.textContent = "No paired devices";
      select.appendChild(opt);
      select.disabled = true;
      chooseBtn.disabled = true;
      return;
    }

    select.disabled = false;
    chooseBtn.disabled = false;
    for (const dev of state.devices) {
      const opt = document.createElement("option");
      opt.value = dev.device_id;
      const tag = dev.connected
        ? "Connected"
        : dev.discovered
          ? "On LAN"
          : "Offline";
      opt.textContent = `${dev.device_name} (${tag})`;
      select.appendChild(opt);
    }

    const preferred =
      state.last_drop_target &&
      state.devices.some((d) => d.device_id === state.last_drop_target)
        ? state.last_drop_target
        : (state.devices.find((d) => d.connected) || state.devices[0]).device_id;
    select.value = preferred;
  }

  async function init() {
    document
      .getElementById("target-select")
      .addEventListener("change", (ev) => {
        invoke("set_last_drop_target", {
          deviceId: ev.target.value || null,
        }).catch((err) => setStatus(String(err), "error"));
      });

    document
      .getElementById("btn-choose-files")
      .addEventListener("click", async () => {
        const deviceId = document.getElementById("target-select").value;
        if (!deviceId) {
          setStatus("Pair a device first.", "error");
          return;
        }
        try {
          const jobId = await invoke("pick_files_and_send", { deviceId });
          if (jobId) setStatus("Transfer started.", "ok");
        } catch (err) {
          setStatus(String(err), "error");
        }
      });

    document.getElementById("btn-open-main").addEventListener("click", () => {
      invoke("open_main").catch(() => {});
    });

    document.addEventListener("keydown", (ev) => {
      if (ev.key === "Escape") {
        getCurrentWindow().close().catch(() => {});
      }
    });

    await listen("quicshare://state-changed", (event) => {
      state = event.payload;
      renderTargets();
    });

    await listen("quicshare://drag-state", (event) => {
      const zone = document.getElementById("drop-zone");
      const label = document.getElementById("drop-label");
      const { hovering, file_count } = event.payload;
      zone.classList.toggle("hovering", hovering);
      label.textContent = hovering
        ? `Release to send ${file_count} file(s)`
        : "Drop files here";
    });

    await listen("quicshare://drop-status", (event) => {
      const { kind, message } = event.payload;
      setStatus(message, kind);
    });

    try {
      state = await invoke("get_state");
      renderTargets();
    } catch (err) {
      setStatus(String(err), "error");
    }
  }

  document.addEventListener("DOMContentLoaded", init);
})();
