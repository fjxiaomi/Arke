//! 每个窗格只保留当前目录的快照。绘制行时只查表，不访问磁盘或等待客户端。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use arke_core::Gen;
use gpui::{Context, Task};

use super::{Explorer, spawn_thread};
use crate::settings::GlobalSettings;

mod scan;
pub(super) use scan::Status;

/// 目录监听只能覆盖当前层，定期检查更深层的修改及仅影响索引的操作。
const POLL: Duration = Duration::from_secs(5);

/// 扫描与定时器都归窗格所有，切换目录或禁用时丢弃任务，防止旧结果写入新目录。
#[derive(Default)]
pub(super) struct RepositoryState {
    dir: Option<PathBuf>,
    /// 已请求的列表代次和版本，重新加载或收到文件变化后触发下一次读取。
    revision: Option<(Gen, u64, bool)>,
    badges: scan::Badges,
    reading: Option<Task<()>>,
    poll: Option<Task<()>>,
}

impl RepositoryState {
    /// 列表中的名称可能包含展开目录的相对路径。没有可靠状态时不绘制角标。
    pub(super) fn status(&self, name: &str) -> Option<Status> {
        self.badges.get(Path::new(name)).copied()
    }
}

impl Explorer {
    /// 只从实际绘制的窗格发起读取。隐藏标签的定时器到期后等下次显示再工作。
    pub(super) fn sync_repository(&mut self, cx: &mut Context<Self>) {
        let enabled = cx
            .try_global::<GlobalSettings>()
            .is_some_and(|g| g.0.read(cx).settings.repository_badges);
        if self.repository.dir.is_some()
            && (!enabled || self.repository.dir.as_deref() != self.current_path())
        {
            self.repository = RepositoryState::default();
        }
        if !enabled || self.pending.is_some() || self.repository.reading.is_some() {
            return;
        }
        let Some(model) = self.model.as_ref().filter(|m| m.complete) else {
            return;
        };
        // 普通列表只保留直属条目的汇总，展开目录或搜索时再保留完整的相对路径。
        let nested = self.tree_expanding() || self.search.mode;
        let revision = (model.generation, model.version, nested);
        if self.repository.revision == Some(revision) {
            return;
        }
        if self.repository.dir.is_none() && !self.media_is_local(&model.path, cx) {
            return;
        }
        let dir = model.path.clone();
        let entries = Arc::clone(&model.entries);
        self.repository.dir = Some(dir.clone());
        self.repository.poll = None;
        self.repository.revision = Some(revision);
        self.repository.reading = Some(cx.spawn(async move |this, cx| {
            // 短暂等待以合并快速导航，后台线程串行读取，避免文件事件风暴并发启动客户端。
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let (tx, rx) = flume::bounded(1);
            spawn_thread("repository-status", move || {
                let result = scan::scan(&dir, &entries, nested, || tx.is_disconnected());
                let _ = tx.send(result);
            });
            let (badges, watching) = rx.recv_async().await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                this.repository.reading = None;
                this.repository.badges = badges;
                if watching {
                    this.repository.poll = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(POLL).await;
                        let _ = this.update(cx, |this, cx| {
                            this.repository.revision = None;
                            cx.notify();
                        });
                    }));
                }
                // 扫描期间若列表发生变化，下一帧会以新版本再读一次。
                cx.notify();
            });
        }));
    }
}
