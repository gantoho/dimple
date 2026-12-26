//! Update slice: optional release check, download and detached installation (ADR-0024).

use std::sync::mpsc;
use std::sync::mpsc::TryRecvError;

use dimple_win::update;
use dimple_win::update::ReleaseInfo;

use crate::app::{App, Effect, MSG_UPDATE_READY, Phase};
use crate::jobs;

/// Result of one background update task (ADR-0024).
pub(in crate::app) enum UpdateOutcome {
    Check(Result<Option<ReleaseInfo>, String>),
    Download(Result<(std::path::PathBuf, std::path::PathBuf), String>),
    DownloadProgress { downloaded: u64, total: Option<u64> },
}

/// A downloaded release waiting for explicit user confirmation before handing
/// the replacement to the detached updater.
pub(in crate::app) struct PreparedUpdate {
    pub(in crate::app) version: String,
    pub(in crate::app) zip: std::path::PathBuf,
    pub(in crate::app) sha256_file: std::path::PathBuf,
}

fn download_percent(downloaded: u64, total: Option<u64>) -> Option<u8> {
    let total = total.filter(|total| *total > 0)?;
    let percent = u128::from(downloaded.min(total)) * 100 / u128::from(total);
    Some(percent.min(100) as u8)
}

fn download_progress_label(downloaded: u64, total: Option<u64>) -> String {
    match download_percent(downloaded, total) {
        Some(percent) => format!("下载 {percent}%"),
        None => "下载中…".to_owned(),
    }
}

impl App {
    /// Label of the update action row: busy state, the download action for a
    /// discovered release, or the plain check action (interaction spec 3.8).
    pub(in crate::app) fn update_action_label(&self) -> String {
        if let Some(prepared) = self.update.prepared.as_ref() {
            return format!("安装 v{}", prepared.version);
        }
        if self.update.busy {
            if self.update.downloading {
                return download_progress_label(self.update.downloaded, self.update.download_total);
            }
            return "检查中…".to_owned();
        }
        match self.update.available.as_ref() {
            Some(release) => format!("下载 v{}", release.version),
            None => "检查更新".to_owned(),
        }
    }

    /// Pushes the derived update title/label into the settings surface and
    /// schedules one paint; state transitions never hand-write a stale label.
    pub(in crate::app) fn sync_update_settings_ui(&mut self) {
        let title = format!("当前版本 {}", update::current_version());
        let label = self.update_action_label();
        if let Some(settings) = self.shell.settings.as_mut() {
            settings.update_title = title;
            settings.update_label = label;
        }
        self.invalidate_main();
    }

    /// Rolls back the optimistic update-busy state when the fixed network
    /// worker pool cannot start. The caller never has a worker to wake it, so
    /// leaving `pending_update` alive would strand the UI in "检查中…".
    pub(in crate::app) fn fail_update_spawn(&mut self, action: &str, error: String) {
        log::warn!("{action} worker unavailable: {error}");
        self.update.pending = None;
        self.update.pending_job = None;
        self.update.busy = false;
        self.update.downloading = false;
        self.update.downloaded = 0;
        self.update.download_total = None;
        let quiet = std::mem::take(&mut self.update.check_quiet);
        if !quiet {
            self.queue_alert(
                "Dimple 更新",
                &format!("{action}失败：无法启动网络工作线程：{error}。"),
            );
        }
        self.sync_update_settings_ui();
    }

    /// Update action row: check for updates, download the release already
    /// found, or explicitly install a prepared package (ADR-0024, ADR-0066).
    pub(in crate::app) fn on_update_action(&mut self) {
        if self.update.busy {
            return;
        }
        if self.update.prepared.is_some() {
            if self.phase != Phase::Idle {
                self.queue_alert("Dimple 更新", "请先结束当前截图，再安装已下载的更新。");
                return;
            }
            if let Some(prepared) = self.update.prepared.take() {
                self.install_prepared_update(prepared);
            }
            return;
        }
        if self.update.available.is_some() {
            self.download_update();
        } else {
            self.check_update_now(false);
        }
    }

    /// Runs the release check on a worker thread so the UI never blocks on
    /// the network. `quiet` only records the result for the settings page.
    pub(in crate::app) fn check_update_now(&mut self, quiet: bool) {
        if self.update.busy {
            return;
        }
        self.update.busy = true;
        self.update.downloading = false;
        self.update.downloaded = 0;
        self.update.download_total = None;
        self.update.check_quiet = quiet;
        let (sender, receiver) = mpsc::channel();
        self.update.pending = Some(receiver);
        let current = update::current_version().to_owned();
        let main_handle = self.shell.main_handle;
        let message_token = self.message_token;
        let job = match jobs::spawn_network(move || {
            let outcome = UpdateOutcome::Check(
                update::check_for_update(&current).map_err(|error| error.to_string()),
            );
            let _ = sender.send(outcome);
            if let Some(handle) = main_handle {
                let _ = handle.post_app_message(MSG_UPDATE_READY, message_token, 0);
            }
        }) {
            Ok(job) => job,
            Err(error) => {
                self.fail_update_spawn("检查更新", error);
                return;
            }
        };
        self.update.pending_job = Some(job);
        if !quiet {
            self.sync_update_settings_ui();
        }
    }

    /// Downloads the release assets on a worker thread (ADR-0024, ADR-0066).
    pub(in crate::app) fn download_update(&mut self) {
        let Some(release) = self.update.available.clone() else {
            return;
        };
        self.update.busy = true;
        self.update.downloading = true;
        self.update.check_quiet = false;
        self.update.downloaded = 0;
        self.update.download_total = None;
        self.sync_update_settings_ui();
        let (sender, receiver) = mpsc::channel();
        self.update.pending = Some(receiver);
        let main_handle = self.shell.main_handle;
        let message_token = self.message_token;
        let job = match jobs::spawn_network(move || {
            let progress_sender = sender.clone();
            let mut last_progress: Option<Option<u8>> = None;
            let outcome = UpdateOutcome::Download((|| {
                let dir = crate::paths::update_cache_dir().map_err(|error| error.to_string())?;
                std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
                let zip = dir.join(format!("dimple-{}-windows-x64.zip", release.version));
                let sha = dir.join(format!("dimple-{}-windows-x64.zip.sha256", release.version));
                let mut report_progress = |downloaded: u64, total: Option<u64>| {
                    let percent = download_percent(downloaded, total);
                    if last_progress == Some(percent) {
                        return;
                    }
                    last_progress = Some(percent);
                    if progress_sender
                        .send(UpdateOutcome::DownloadProgress { downloaded, total })
                        .is_ok()
                        && let Some(handle) = main_handle
                    {
                        let _ = handle.post_app_message(MSG_UPDATE_READY, message_token, 0);
                    }
                };
                update::download_with_progress(&release.zip_url, &zip, &mut report_progress)
                    .map_err(|error| error.to_string())?;
                update::download(&release.sha256_url, &sha).map_err(|error| error.to_string())?;
                Ok((zip, sha))
            })());
            let _ = sender.send(outcome);
            if let Some(handle) = main_handle {
                let _ = handle.post_app_message(MSG_UPDATE_READY, message_token, 0);
            }
        }) {
            Ok(job) => job,
            Err(error) => {
                self.fail_update_spawn("下载更新", error);
                return;
            }
        };
        self.update.pending_job = Some(job);
    }

    /// Consumes one update task message. Progress messages update the label
    /// and keep the receiver alive; completion advances the flow (ADR-0066).
    pub(in crate::app) fn on_update_ready(&mut self) {
        let Some(receiver) = self.update.pending.take() else {
            return;
        };
        let outcome = match receiver.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => {
                self.update.pending = Some(receiver);
                return;
            }
            Err(TryRecvError::Disconnected) => {
                self.update.busy = false;
                self.update.downloading = false;
                self.update.downloaded = 0;
                self.update.download_total = None;
                self.update.pending = None;
                self.update.pending_job = None;
                let quiet = std::mem::take(&mut self.update.check_quiet);
                if !quiet {
                    self.queue_alert("Dimple 更新", "更新任务提前终止，请重试。");
                }
                self.sync_update_settings_ui();
                return;
            }
        };
        if let UpdateOutcome::DownloadProgress { downloaded, total } = outcome {
            self.update.pending = Some(receiver);
            if self.update.busy && self.update.downloading {
                self.update.downloaded = downloaded;
                self.update.download_total = total;
                self.sync_update_settings_ui();
            }
            return;
        }
        let quiet = self.update.check_quiet;
        self.update.check_quiet = false;
        self.update.pending_job = None;
        self.update.busy = false;
        self.update.downloading = false;
        self.update.downloaded = 0;
        self.update.download_total = None;
        match outcome {
            UpdateOutcome::Check(result) => match result {
                Ok(Some(release))
                    if self
                        .context
                        .config
                        .updated_to
                        .as_deref()
                        .is_some_and(|tag| tag.trim_start_matches('v') == release.version) =>
                {
                    // Already installed through self-update; never offer the
                    // same tag again even if embedded versions lag behind.
                    self.update.available = None;
                    if !quiet {
                        self.queue_info("Dimple 更新", "已是最新版本。");
                    }
                }
                Ok(Some(release)) => {
                    let message = format!(
                        "发现新版本 v{}；点击“下载 v{}”获取更新包，下载完成后可选择是否立即安装。",
                        release.version, release.version
                    );
                    self.update.available = Some(release);
                    if !quiet {
                        self.queue_info("Dimple 更新", &message);
                    }
                }
                Ok(None) => {
                    self.update.available = None;
                    if !quiet {
                        self.queue_info("Dimple 更新", "已是最新版本。");
                    }
                }
                Err(error) => {
                    log::warn!("update check failed: {error}");
                    if !quiet {
                        self.queue_alert("Dimple 更新", &format!("检查更新失败：{error}。"));
                    }
                }
            },
            UpdateOutcome::Download(result) => match result {
                Ok((zip, sha)) => {
                    let Some(release) = self.update.available.as_ref() else {
                        log::warn!("update download completed without release metadata");
                        self.sync_update_settings_ui();
                        return;
                    };
                    let prepared = PreparedUpdate {
                        version: release.version.clone(),
                        zip,
                        sha256_file: sha,
                    };
                    let version = prepared.version.clone();
                    self.update.prepared = Some(prepared);
                    if self.exiting {
                        // No modal prompt or install during shutdown.
                    } else if self.phase == Phase::Idle {
                        self.effects.push(Effect::ConfirmUpdateInstall { version });
                    } else {
                        self.queue_info(
                            "Dimple 更新",
                            &format!(
                                "新版本 v{version} 已下载；结束当前操作后点击“安装 v{version}”完成更新。"
                            ),
                        );
                    }
                }
                Err(error) => {
                    log::warn!("update download failed: {error}");
                    self.queue_alert("Dimple 更新", &format!("下载更新失败：{error}。"));
                }
            },
            UpdateOutcome::DownloadProgress { .. } => {}
        }
        self.sync_update_settings_ui();
    }

    /// Runs after the user chooses "Yes" in the download-complete confirmation
    /// dialog. A stale confirmation for another prepared version is ignored;
    /// declining the dialog never calls this method and leaves the package
    /// available for a later explicit click on the install button.
    pub(in crate::app) fn accept_update_install(&mut self, version: &str) {
        let Some(prepared) = self.update.prepared.take() else {
            return;
        };
        if self.exiting || prepared.version != version {
            self.update.prepared = Some(prepared);
            return;
        }
        if self.phase != Phase::Idle {
            self.update.prepared = Some(prepared);
            self.queue_alert("Dimple 更新", "请先结束当前截图，再安装已下载的更新。");
            return;
        }
        self.install_prepared_update(prepared);
    }

    /// Hands a downloaded release to the detached updater. The pending tag is
    /// persisted instead of `updated_to`; only the restarted binary confirms it
    /// at startup, so any failure keeps the release offerable.
    pub(in crate::app) fn install_prepared_update(&mut self, prepared: PreparedUpdate) {
        self.install_prepared_update_with(prepared, |pid, zip, sha, exe| {
            update::spawn_updater(pid, zip, sha, exe).map_err(|error| error.to_string())
        });
    }

    /// Same install transaction with an injectable launcher so failure-path
    /// tests can roll back the pending marker without starting PowerShell.
    pub(in crate::app) fn install_prepared_update_with(
        &mut self,
        prepared: PreparedUpdate,
        spawn_updater: impl FnOnce(
            u32,
            &std::path::Path,
            &std::path::Path,
            &std::path::Path,
        ) -> Result<(), String>,
    ) {
        if self.phase != Phase::Idle {
            self.update.prepared = Some(prepared);
            self.queue_alert("Dimple 更新", "请先结束当前截图，再安装已下载的更新。");
            return;
        }
        let exe = match update::current_exe_path() {
            Ok(exe) => exe,
            Err(error) => {
                self.update.prepared = Some(prepared);
                self.queue_alert("Dimple 更新", &format!("更新失败：{error}。"));
                return;
            }
        };
        let previous_pending = self.context.config.pending_update.clone();
        let mut with_pending = self.context.config.clone();
        with_pending.pending_update = Some(prepared.version.clone());
        if let Err(error) = with_pending.save(&self.context.paths.settings_file) {
            self.update.prepared = Some(prepared);
            self.queue_alert(
                "Dimple 更新",
                &format!("更新失败：无法保存更新状态：{error}。"),
            );
            return;
        }
        self.context.config = with_pending;
        if let Err(error) = spawn_updater(
            std::process::id(),
            &prepared.zip,
            &prepared.sha256_file,
            &exe,
        ) {
            log::warn!("update install failed: {error}");
            let mut rollback = self.context.config.clone();
            rollback.pending_update = previous_pending;
            if let Err(save_error) = rollback.save(&self.context.paths.settings_file) {
                log::warn!("failed to roll back pending update state: {save_error}");
            }
            self.context.config = rollback;
            self.update.prepared = Some(prepared);
            self.queue_alert("Dimple 更新", &format!("更新失败：{error}。"));
            return;
        }
        self.invalidate_main();
        self.request_exit();
    }
}
