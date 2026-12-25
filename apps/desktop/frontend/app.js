(() => {
  "use strict";

  const { invoke } = window.__TAURI__.core;
  const { listen } = window.__TAURI__.event;

  const TAB_TITLES = {
    devices: "Devices",
    pair: "Pair",
    transfers: "Transfers",
    settings: "Settings",
  };

  let state = null;
  let activeTab = "devices";
  let toastTimer = null;

  function el(tag, attrs = {}, children = []) {
    const node = document.createElement(tag);
    for (const [key, val] of Object.entries(attrs)) {
      if (key === "class") {
        node.className = val;
      } else if (key === "text") {
        node.textContent = val;
      } else if (key.startsWith("on") && typeof val === "function") {
        node.addEventListener(key.slice(2), val);
      } else if (val !== undefined && val !== null) {
        node.setAttribute(key, String(val));
      }
    }
    for (const child of children) {
      if (child !== null && child !== undefined) {
        node.appendChild(typeof child === "string" ? document.createTextNode(child) : child);
      }
    }
    return node;
  }

  function formatBytes(bytes) {
    const n = Number(bytes) || 0;
    if (n >= 1024 ** 3) return `${(n / 1024 ** 3).toFixed(2)} GiB`;
    if (n >= 1024 ** 2) return `${(n / 1024 ** 2).toFixed(2)} MiB`;
    if (n >= 1024) return `${(n / 1024).toFixed(1)} KiB`;
    return `${n} B`;
  }

  function showToast(message, kind = "ok") {
    const toast = document.getElementById("toast");
    toast.textContent = message;
    toast.className = `toast ${kind}`;
    if (toastTimer) clearTimeout(toastTimer);
    toastTimer = setTimeout(() => {
      toast.className = "toast hidden";
    }, 4500);
  }

  function setTab(tab) {
    activeTab = tab;
    document.getElementById("page-title").textContent = TAB_TITLES[tab] || tab;
    for (const btn of document.querySelectorAll(".nav-item")) {
      btn.classList.toggle("active", btn.dataset.tab === tab);
    }
    for (const key of Object.keys(TAB_TITLES)) {
      const section = document.getElementById(`view-${key}`);
      section.classList.toggle("hidden", key !== tab);
    }
  }

  function renderHeader() {
    document.getElementById("sidebar-device-name").textContent = state.device_name;
    const pauseBtn = document.getElementById("btn-clipboard-pause");
    pauseBtn.textContent = state.global_clipboard_paused
      ? "Clipboard: Paused"
      : "Clipboard: Active";
    pauseBtn.className = state.global_clipboard_paused
      ? "btn btn-sm btn-danger"
      : "btn btn-sm";

    const badge = document.getElementById("pending-badge");
    const count = state.pending_offers.length;
    badge.textContent = String(count);
    badge.classList.toggle("hidden", count === 0);
  }

  function renderDevices() {
    const container = document.getElementById("view-devices");
    container.replaceChildren();

    if (state.devices.length === 0) {
      container.appendChild(
        el("div", { class: "empty-state" }, [
          el("strong", { text: "No paired devices yet" }),
          el("p", {
            text: "Open the Pair tab to generate a code or connect to another device on your network.",
          }),
        ]),
      );
      return;
    }

    for (const dev of state.devices) {
      const statusText = dev.connected
        ? "Connected"
        : dev.discovered
          ? "On LAN"
          : "Offline";
      const statusClass = dev.connected
        ? "badge ok"
        : dev.discovered
          ? "badge warn"
          : "badge";

      const clipCheckbox = el("input", {
        type: "checkbox",
        onchange: async (ev) => {
          try {
            await invoke("set_device_clipboard_sync", {
              deviceId: dev.device_id,
              enabled: ev.target.checked,
            });
          } catch (err) {
            ev.target.checked = !ev.target.checked;
            showToast(String(err), "error");
          }
        },
      });
      clipCheckbox.checked = dev.clipboard_sync;

      const autoCheckbox = el("input", {
        type: "checkbox",
        onchange: async (ev) => {
          try {
            await invoke("set_device_auto_accept", {
              deviceId: dev.device_id,
              enabled: ev.target.checked,
            });
          } catch (err) {
            ev.target.checked = !ev.target.checked;
            showToast(String(err), "error");
          }
        },
      });
      autoCheckbox.checked = dev.auto_accept;

      const card = el("div", { class: "card device-card" }, [
        el("div", { class: "card-header" }, [
          el("div", { class: "device-meta" }, [
            el("div", { class: "device-title-row" }, [
              el("span", { class: "device-name", text: dev.device_name }),
              el("span", { class: statusClass, text: statusText }),
            ]),
            el("span", { class: "device-id mono", text: dev.short_id }),
          ]),
          el("div", { class: "device-actions" }, [
            el("button", {
              class: "btn btn-primary btn-sm",
              type: "button",
              text: "Send Files…",
              onclick: async () => {
                try {
                  const jobId = await invoke("pick_files_and_send", {
                    deviceId: dev.device_id,
                  });
                  if (jobId) {
                    setTab("transfers");
                    showToast("Transfer started.");
                  }
                } catch (err) {
                  showToast(String(err), "error");
                }
              },
            }),
            el("button", {
              class: "btn btn-danger btn-sm",
              type: "button",
              text: "Remove",
              onclick: async () => {
                try {
                  await invoke("remove_device", { deviceId: dev.device_id });
                  showToast(`Removed ${dev.device_name}.`);
                } catch (err) {
                  showToast(String(err), "error");
                }
              },
            }),
          ]),
        ]),
        el("div", { class: "device-toggles" }, [
          el("label", { class: "toggle" }, [
            clipCheckbox,
            el("span", { text: "Clipboard sync" }),
          ]),
          el("label", { class: "toggle" }, [
            autoCheckbox,
            el("span", { text: "Auto-accept files" }),
          ]),
        ]),
      ]);
      container.appendChild(card);
    }
  }

  function renderPair() {
    const offerBox = document.getElementById("pair-offer-area");
    const startBtn = document.getElementById("btn-start-pair");
    const cancelBtn = document.getElementById("btn-cancel-pair");
    const offer = state.active_pairing;

    if (offer && offer.active) {
      offerBox.classList.remove("hidden");
      cancelBtn.classList.remove("hidden");
      startBtn.textContent = "Regenerate Code";
      document.getElementById("pair-offer-code").textContent = offer.code;
      document.getElementById("pair-offer-addr").textContent =
        offer.addresses[0] || `127.0.0.1:${offer.port}`;
      document.getElementById("pair-offer-expiry").textContent =
        `Expires in ${offer.expires_in_secs}s`;
    } else {
      offerBox.classList.add("hidden");
      cancelBtn.classList.add("hidden");
      startBtn.textContent = "Generate Code";
    }
  }

  function renderTransfers() {
    const container = document.getElementById("view-transfers");
    container.replaceChildren();

    if (state.pending_offers.length > 0) {
      for (const offer of state.pending_offers) {
        const list = el(
          "ul",
          { class: "file-list" },
          offer.files.map((f) =>
            el("li", { text: `${f.name} (${formatBytes(f.size)})` }),
          ),
        );
        const card = el("div", { class: "card offer-card" }, [
          el("div", { class: "card-header" }, [
            el("div", {}, [
              el("h2", {
                class: "card-title",
                text: `Incoming from ${offer.peer_name}`,
              }),
              el("p", {
                class: "card-desc",
                text: `${offer.files.length} file(s) · ${formatBytes(offer.total_bytes)}`,
              }),
            ]),
            el("div", { class: "device-actions" }, [
              el("button", {
                class: "btn btn-primary btn-sm",
                type: "button",
                text: "Accept",
                onclick: async () => {
                  try {
                    await invoke("respond_to_offer", {
                      transferId: offer.transfer_id,
                      accept: true,
                    });
                  } catch (err) {
                    showToast(String(err), "error");
                  }
                },
              }),
              el("button", {
                class: "btn btn-danger btn-sm",
                type: "button",
                text: "Reject",
                onclick: async () => {
                  try {
                    await invoke("respond_to_offer", {
                      transferId: offer.transfer_id,
                      accept: false,
                    });
                  } catch (err) {
                    showToast(String(err), "error");
                  }
                },
              }),
            ]),
          ]),
          list,
        ]);
        container.appendChild(card);
      }
    }

    if (state.transfers.length === 0 && state.pending_offers.length === 0) {
      container.appendChild(
        el("div", { class: "empty-state" }, [
          el("strong", { text: "No transfers yet" }),
          el("p", {
            text: "Send files from the Devices tab or drop them onto the tray Drop Box.",
          }),
        ]),
      );
      return;
    }

    for (const tx of state.transfers) {
      const badgeClass =
        tx.status === "completed"
          ? "badge ok"
          : tx.status === "failed" || tx.status === "rejected"
            ? "badge danger"
            : tx.status === "active" || tx.status === "pending"
              ? "badge warn"
              : "badge";

      const title =
        tx.direction === "send"
          ? `To ${tx.peer_name}`
          : `From ${tx.peer_name}`;
      const summary =
        tx.files.length === 1
          ? tx.files[0].name
          : `${tx.files.length} files`;

      const prog = el("progress", {
        class: "transfer-progress",
        max: Math.max(1, tx.total_bytes),
        value:
          tx.status === "completed"
            ? Math.max(1, tx.total_bytes)
            : Math.min(tx.bytes_transferred, Math.max(1, tx.total_bytes)),
      });

      const footerLeft = tx.error
        ? `${formatBytes(tx.bytes_transferred)} / ${formatBytes(tx.total_bytes)} — ${tx.error}`
        : `${formatBytes(tx.bytes_transferred)} / ${formatBytes(tx.total_bytes)}`;

      const footerChildren = [el("span", { text: footerLeft })];
      if (tx.status === "active" || tx.status === "pending") {
        footerChildren.push(
          el("button", {
            class: "btn btn-sm",
            type: "button",
            text: "Cancel",
            onclick: async () => {
              try {
                await invoke("cancel_transfer", {
                  transferId: tx.transfer_id,
                });
              } catch (err) {
                showToast(String(err), "error");
              }
            },
          }),
        );
      }

      container.appendChild(
        el("div", { class: "card" }, [
          el("div", { class: "card-header" }, [
            el("div", {}, [
              el("div", { class: "device-name", text: `${title} · ${summary}` }),
            ]),
            el("span", { class: badgeClass, text: tx.status }),
          ]),
          prog,
          el("div", { class: "transfer-footer" }, footerChildren),
        ]),
      );
    }
  }

  function renderSettings() {
    const nameInput = document.getElementById("setting-device-name");
    if (document.activeElement !== nameInput) {
      nameInput.value = state.device_name;
    }
    document.getElementById("setting-download-dir").value = state.download_dir;
    document.getElementById("setting-clipboard-paused").checked =
      state.global_clipboard_paused;
    document.getElementById("setting-autostart").checked =
      state.autostart_enabled;
    document.getElementById("info-device-id").textContent = state.local_device_id;
    document.getElementById("info-listen-addr").textContent = state.listen_addr;
    document.getElementById("info-data-dir").textContent = state.data_dir;
    document.getElementById("info-version").textContent =
      `app ${state.app_version} / core ${state.core_version}`;
  }

  function renderAll() {
    if (!state) return;
    renderHeader();
    renderDevices();
    renderPair();
    renderTransfers();
    renderSettings();
  }

  function bindStaticHandlers() {
    for (const btn of document.querySelectorAll(".nav-item")) {
      btn.addEventListener("click", () => setTab(btn.dataset.tab));
    }

    document.getElementById("btn-open-dropbox").addEventListener("click", () => {
      invoke("open_dropbox").catch((err) => showToast(String(err), "error"));
    });

    document
      .getElementById("btn-clipboard-pause")
      .addEventListener("click", async () => {
        if (!state) return;
        try {
          await invoke("set_global_clipboard_paused", {
            paused: !state.global_clipboard_paused,
          });
        } catch (err) {
          showToast(String(err), "error");
        }
      });

    document
      .getElementById("btn-start-pair")
      .addEventListener("click", async () => {
        try {
          await invoke("start_pairing_offer");
        } catch (err) {
          showToast(String(err), "error");
        }
      });

    document
      .getElementById("btn-cancel-pair")
      .addEventListener("click", () => {
        invoke("cancel_pairing_offer").catch((err) =>
          showToast(String(err), "error"),
        );
      });

    document
      .getElementById("btn-copy-pair-addr")
      .addEventListener("click", async () => {
        const addr = document.getElementById("pair-offer-addr").textContent;
        if (!addr) return;
        try {
          await navigator.clipboard.writeText(addr);
          showToast("Copied pairing address.");
        } catch {
          showToast("Could not access clipboard.", "error");
        }
      });

    document
      .getElementById("join-pair-form")
      .addEventListener("submit", async (ev) => {
        ev.preventDefault();
        const addr = document.getElementById("join-addr").value.trim();
        const code = document.getElementById("join-code").value.trim();
        const btn = document.getElementById("btn-join-pair");
        btn.disabled = true;
        try {
          const peer = await invoke("join_pairing_offer", { addr, code });
          document.getElementById("join-code").value = "";
          showToast(`Paired with ${peer.device_name}.`);
          setTab("devices");
        } catch (err) {
          showToast(String(err), "error");
        } finally {
          btn.disabled = false;
        }
      });

    document
      .getElementById("btn-save-name")
      .addEventListener("click", async () => {
        const name = document.getElementById("setting-device-name").value;
        try {
          await invoke("update_device_name", { name });
          showToast("Device name updated.");
        } catch (err) {
          showToast(String(err), "error");
        }
      });

    document
      .getElementById("btn-pick-download-dir")
      .addEventListener("click", async () => {
        try {
          const selected = await invoke("pick_download_dir");
          if (selected) showToast("Download folder updated.");
        } catch (err) {
          showToast(String(err), "error");
        }
      });

    document
      .getElementById("setting-clipboard-paused")
      .addEventListener("change", async (ev) => {
        try {
          await invoke("set_global_clipboard_paused", {
            paused: ev.target.checked,
          });
        } catch (err) {
          ev.target.checked = !ev.target.checked;
          showToast(String(err), "error");
        }
      });

    document
      .getElementById("setting-autostart")
      .addEventListener("change", async (ev) => {
        try {
          await invoke("set_autostart", { enabled: ev.target.checked });
          showToast(
            ev.target.checked
              ? "Autostart enabled."
              : "Autostart disabled.",
          );
        } catch (err) {
          ev.target.checked = !ev.target.checked;
          showToast(String(err), "error");
        }
      });

    document
      .getElementById("btn-copy-device-id")
      .addEventListener("click", async () => {
        if (!state) return;
        try {
          await navigator.clipboard.writeText(state.local_device_id);
          showToast("Copied Device ID.");
        } catch {
          showToast("Could not access clipboard.", "error");
        }
      });
  }

  async function init() {
    bindStaticHandlers();
    await listen("quicshare://state-changed", (event) => {
      state = event.payload;
      renderAll();
    });
    try {
      state = await invoke("get_state");
      renderAll();
    } catch (err) {
      showToast(String(err), "error");
    }
  }

  document.addEventListener("DOMContentLoaded", init);
})();
