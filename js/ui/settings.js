import { apiGetSettings, apiSaveSettings, apiSelectFolder } from "../services/api.js";

// DOM Elements
let elDownloadsDirInput, elBtnSelectDir, elConcurrencySelect,
    elConcurrentTasksSelect, elTransferProviderSelect, elAutoTransferCheckbox,
    elPlaybackSpeedSelect, elNotificationsCheckbox, elBtnSave;

function getElements() {
  elDownloadsDirInput = document.getElementById("settings-downloads-dir");
  elBtnSelectDir = document.getElementById("btn-settings-select-dir");
  elConcurrencySelect = document.getElementById("settings-concurrency");
  elConcurrentTasksSelect = document.getElementById("settings-concurrent-tasks");
  elTransferProviderSelect = document.getElementById("settings-transfer-provider");
  elAutoTransferCheckbox = document.getElementById("settings-auto-transfer");
  elPlaybackSpeedSelect = document.getElementById("settings-playback-speed");
  elNotificationsCheckbox = document.getElementById("settings-notifications");
  elBtnSave = document.getElementById("btn-settings-save");
}

async function loadSettingsFromServer() {
  getElements();
  try {
    const data = await apiGetSettings();
    if (data.success && data.settings) {
      const s = data.settings;
      if (elDownloadsDirInput) elDownloadsDirInput.value = s.downloadsDir || "";
      if (elConcurrencySelect) {
        const val = String(s.maxConcurrency || 16);
        elConcurrencySelect.value = elConcurrencySelect.querySelector(`option[value="${val}"]`) ? val : "16";
      }
      if (elConcurrentTasksSelect) {
        const val = String(s.maxConcurrentTasks || 4);
        elConcurrentTasksSelect.value = elConcurrentTasksSelect.querySelector(`option[value="${val}"]`) ? val : "4";
      }
      if (elTransferProviderSelect) {
        elTransferProviderSelect.value = s.transferProvider || "gofile";
      }
      if (elAutoTransferCheckbox) {
        elAutoTransferCheckbox.checked = !!s.autoUploadTransfer;
      }
      if (elPlaybackSpeedSelect) elPlaybackSpeedSelect.value = String(s.defaultPlaybackSpeed || 1);
      if (elNotificationsCheckbox) elNotificationsCheckbox.checked = !!s.showNotifications;
    }
  } catch (err) {
    console.error("Ayarlar sunucudan yüklenemedi:", err);
  }
}

async function saveSettingsToServer() {
  getElements();
  if (!elBtnSave) return;

  elBtnSave.disabled = true;
  elBtnSave.innerHTML = '<i class="fa-solid fa-spinner fa-spin mr-1.5"></i> kaydediliyor...';

  const settingsData = {
    downloadsDir: elDownloadsDirInput ? elDownloadsDirInput.value.trim() : "",
    maxConcurrency: elConcurrencySelect ? parseInt(elConcurrencySelect.value, 10) : 16,
    maxConcurrentTasks: elConcurrentTasksSelect ? parseInt(elConcurrentTasksSelect.value, 10) : 4,
    transferProvider: elTransferProviderSelect ? elTransferProviderSelect.value : "gofile",
    autoUploadTransfer: elAutoTransferCheckbox ? elAutoTransferCheckbox.checked : false,
    defaultPlaybackSpeed: elPlaybackSpeedSelect ? parseFloat(elPlaybackSpeedSelect.value) : 1,
    showNotifications: elNotificationsCheckbox ? elNotificationsCheckbox.checked : true
  };

  try {
    const data = await apiSaveSettings(settingsData);
    if (data.success) {
      alert("Ayarlar başarıyla kaydedildi.");
      // Ayarlar kaydolduktan sonra kütüphanenin de yenilenmesi gerekir çünkü downloadsDir değişmiş olabilir.
      if (window.refreshLibraryList) {
        window.refreshLibraryList();
      }
    } else {
      alert("Ayarlar kaydedilemedi: " + (data.error || "Bilinmeyen hata"));
    }
  } catch (err) {
    alert("Ayarlar kaydedilirken hata oluştu: " + err.message);
  } finally {
    elBtnSave.disabled = false;
    elBtnSave.innerHTML = '<span class="material-symbols-outlined text-[18px]">save</span> ayarları_kaydet.';
  }
}

async function handleSelectFolder() {
  try {
    const data = await apiSelectFolder();
    if (data.success && data.path) {
      if (elDownloadsDirInput) elDownloadsDirInput.value = data.path;
    } else if (data.error) {
      alert("Klasör seçilemedi: " + data.error);
    }
  } catch (err) {
    alert("Klasör seçici açılamadı: " + err.message);
  }
}

export function initSettings() {
  getElements();

  if (elBtnSelectDir) {
    elBtnSelectDir.addEventListener("click", handleSelectFolder);
  }

  if (elBtnSave) {
    elBtnSave.addEventListener("click", saveSettingsToServer);
  }

  // İlk yükleme
  loadSettingsFromServer();
}
