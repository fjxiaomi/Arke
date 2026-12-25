//! 限制并发的后台任务。每个活跃目录持有一份可增量复用的索引，完成后交回等待事件的任务。

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use arke_core::fs::RealFs;
use arke_core::vcs::{Compared, Scanner, Seen, Told, VcsStatus, watch_paths};
use arke_core::{EntryKind, Fs};

use super::watch::{Changes, Watches};
use super::{Badges, Visible};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::explorer) enum Status {
    Clean,
    Changed,
    Conflict,
}

impl From<VcsStatus> for Status {
    fn from(status: VcsStatus) -> Self {
        match status {
            VcsStatus::Unchanged => Self::Clean,
            VcsStatus::Conflicted => Self::Conflict,
            VcsStatus::Added | VcsStatus::Modified | VcsStatus::Untracked => Self::Changed,
        }
    }
}

/// 全量结果替换旧表，增量结果只覆盖本轮触及的条目。暂时无法读取的沿用上次的状态。
pub(super) struct Update {
    names: Option<HashSet<Arc<str>>>,
    items: Badges,
    unread: Vec<Arc<str>>,
}

impl Update {
    pub(super) fn apply(mut self, badges: &mut Badges) {
        for name in self.unread {
            if let Some(&status) = badges.get(&name) {
                self.items.insert(name, status);
            }
        }
        if let Some(names) = self.names {
            for name in names {
                badges.remove(&name);
            }
            badges.extend(self.items);
        } else {
            *badges = self.items;
        }
    }
}

pub(super) enum Batch {
    Progress(Badges),
    Done(Box<Worker>, Option<Update>, Duration),
}

/// 同一份工作状态只在一个线程上使用，直到结果交回才能开始下次扫描。
pub(super) struct Job {
    worker: Box<Worker>,
    tx: flume::Sender<Batch>,
}

impl Job {
    pub(super) fn new(worker: Box<Worker>, tx: flume::Sender<Batch>) -> Self {
        Self { worker, tx }
    }

    pub(super) fn cancelled(&self) -> bool {
        self.tx.is_disconnected()
    }

    pub(super) fn run(mut self) {
        let update = self.worker.read(&self.tx);
        let retry = update.as_ref().is_none_or(|u| !u.unread.is_empty());
        let delay = if retry {
            3
        } else if self.worker.watches.incomplete {
            15
        } else {
            120
        };
        let _ = self
            .tx
            .send(Batch::Done(self.worker, update, Duration::from_secs(delay)));
    }
}

pub(super) struct Worker {
    dir: PathBuf,
    pub(super) changes: Changes,
    visible: Visible,
    compared: Compared,
    watches: Watches,
    inside: bool,
}

impl Worker {
    pub(super) fn new(dir: PathBuf, changes: Changes, visible: Visible) -> Box<Self> {
        Box::new(Self {
            dir,
            changes,
            visible,
            compared: Compared::for_badges(),
            watches: Watches::default(),
            inside: false,
        })
    }

    /// 先监听后读取，避免首次扫描时遗漏修改。仓库外不递归监听整个磁盘。
    fn reset(&mut self) {
        self.compared = Compared::for_badges();
        let mut watches = Watches::default();
        let repo = watch_paths(&RealFs, &self.dir);
        self.inside = repo.is_some();
        watches.add(self.dir.clone(), self.inside, &self.changes, None);
        if let Some((root, records)) = repo {
            for path in records {
                if !path.starts_with(&self.dir) {
                    watches.records(&path, true, &self.changes);
                }
            }
            // 上层的忽略规则可能改变本目录所有未跟踪条目的显示。
            for parent in self
                .dir
                .ancestors()
                .skip(1)
                .take_while(|p| p.starts_with(&root))
            {
                watches.records(parent, false, &self.changes);
            }
        }
        self.watches = watches;
    }

    fn read(&mut self, tx: &flume::Sender<Batch>) -> Option<Update> {
        let stale = || tx.is_disconnected();
        let names = self.changes.take();
        if names.as_ref().is_some_and(HashSet::is_empty) {
            return None;
        }
        if names.is_none() {
            self.reset();
        }
        let mut entries = if let Some(changed) = &names {
            let mut entries = Vec::with_capacity(changed.len());
            for name in changed {
                match RealFs.stat(&self.dir.join(&**name)) {
                    Ok(entry) => entries.push(entry),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return None,
                }
            }
            entries
        } else {
            RealFs
                .read_dir(&self.dir)
                .ok()?
                .collect::<Result<Vec<_>, _>>()
                .ok()?
        };
        if stale() {
            return None;
        }
        let visible = self.visible.lock().clone();
        entries.sort_by_key(|entry| (!visible.contains(&entry.name), entry.kind == EntryKind::Dir));
        let mut progress = Badges::new();
        let mut last = Instant::now();
        let mut tell = |told: Told<'_>| match told {
            Told::Own(roots) => {
                // 在读取子仓库前启动监听，深层变化只刷新对应的仓库根图标。
                for root in roots {
                    self.watches.add(
                        self.dir.join(&**root),
                        true,
                        &self.changes,
                        Some(Arc::clone(root)),
                    );
                }
            }
            Told::Is(name, status) => {
                progress.insert(Arc::clone(name), status.into());
                if !self.inside
                    || progress.len() == 512
                    || last.elapsed() >= Duration::from_millis(50)
                {
                    let _ = tx.send(Batch::Progress(std::mem::take(&mut progress)));
                    last = Instant::now();
                }
            }
        };
        let cached = if self.inside && names.is_some() {
            self.compared
                .recheck(&RealFs, &self.dir, &entries, &stale, &mut tell)
        } else {
            None
        };
        let scan = match cached {
            Some(scan) => scan,
            None => Scanner::new(&RealFs, &mut self.compared, &stale)
                .scan(&self.dir, &entries, &|_| Seen::New, &mut tell)
                .ok()?,
        };
        let items = scan
            .items
            .into_iter()
            .map(|(name, status)| (name, status.into()))
            .collect();
        Some(Update {
            names,
            items,
            unread: scan.unread,
        })
    }
}

#[cfg(test)]
mod tests;
