//! 文件变化按当前层的第一段路径归并。仓库记录变化使解析结果失效，下一轮完整读取。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::Fs;
use arke_core::fs::{RealFs, WatchEvent};
use parking_lot::Mutex;

/// 脏集合与容量为一的唤醒信号分离，批量编译只需一次唤醒，超限转为完整校验。
#[derive(Clone)]
pub(super) struct Changes {
    pending: Arc<Mutex<Option<HashSet<Arc<str>>>>>,
    wake: flume::Sender<()>,
}

impl Changes {
    pub(super) fn new() -> (Self, flume::Receiver<()>) {
        let (wake, rx) = flume::bounded(1);
        (
            Self {
                pending: Arc::default(),
                wake,
            },
            rx,
        )
    }

    pub(super) fn all(&self) {
        *self.pending.lock() = None;
        let _ = self.wake.try_send(());
    }

    /// 取走当前批次后立即重新接收事件，扫描过程中的变化留到下一轮处理。
    pub(super) fn take(&self) -> Option<HashSet<Arc<str>>> {
        std::mem::replace(&mut *self.pending.lock(), Some(HashSet::new()))
    }

    fn changed(&self, dir: &Path, event: WatchEvent, child: Option<&Arc<str>>) {
        let WatchEvent::Changed(paths) = event else {
            self.all();
            return;
        };
        let mut pending = self.pending.lock();
        let Some(names) = pending.as_mut() else {
            return;
        };
        for path in paths {
            if let Some(name) = child {
                names.insert(Arc::clone(name));
                break;
            }
            let Ok(relative) = path.strip_prefix(dir) else {
                *pending = None;
                break;
            };
            let Some(first) = relative.iter().next().and_then(|s| s.to_str()) else {
                *pending = None;
                break;
            };
            if first == ".git" || first == ".svn" || first == ".gitignore" || names.len() >= 512 {
                *pending = None;
                break;
            }
            names.insert(Arc::from(first));
        }
        drop(pending);
        let _ = self.wake.try_send(());
    }
}

/// 仅监听当前工作目录树及其管理记录，普通父目录下只递归监听确认是仓库的项目。
#[derive(Default)]
pub(super) struct Watches {
    guards: Vec<Box<dyn Send>>,
    children: HashSet<Arc<str>>,
    pub(super) incomplete: bool,
}

impl Watches {
    /// 外部管理目录的 HEAD、引用和索引，以及祖先忽略文件的改变会使本层缓存失效。
    pub(super) fn records(&mut self, path: &Path, recursive: bool, changes: &Changes) {
        if self.guards.len() >= 64 {
            self.incomplete = true;
            return;
        }
        let changes = changes.clone();
        let callback = Box::new(move |event| {
            if !recursive
                && let WatchEvent::Changed(paths) = &event
                && !paths.iter().any(|p| {
                    p.ends_with(".gitignore") || p.ends_with(".git") || p.ends_with(".svn")
                })
            {
                return;
            }
            changes.all();
        });
        let guard = if recursive {
            RealFs.watch_tree(path, callback)
        } else {
            RealFs.watch(path, callback)
        };
        match guard {
            Ok(guard) => self.guards.push(guard),
            Err(_) => self.incomplete = true,
        }
    }

    pub(super) fn add(
        &mut self,
        path: PathBuf,
        recursive: bool,
        changes: &Changes,
        child: Option<Arc<str>>,
    ) {
        if self.guards.len() >= 64 {
            self.incomplete = true;
            return;
        }
        if let Some(name) = &child
            && !self.children.insert(Arc::clone(name))
        {
            return;
        }
        let dir = path.clone();
        let changes = changes.clone();
        let callback = Box::new(move |event| changes.changed(&dir, event, child.as_ref()));
        let guard = if recursive {
            RealFs.watch_tree(&path, callback)
        } else {
            RealFs.watch(&path, callback)
        };
        match guard {
            Ok(guard) => self.guards.push(guard),
            Err(_) => self.incomplete = true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_coalesce_without_losing_changes_during_a_read() {
        let (changes, wake) = Changes::new();
        let dir = Path::new("repo");
        assert!(changes.take().is_none());
        for path in ["a/x", "a/y", "b/z"] {
            changes.changed(dir, WatchEvent::Changed(vec![dir.join(path)]), None);
        }
        assert_eq!(wake.len(), 1);
        assert_eq!(
            changes.take().unwrap(),
            HashSet::from([Arc::from("a"), Arc::from("b")])
        );
        changes.changed(dir, WatchEvent::Changed(vec![dir.join(".git/index")]), None);
        assert!(changes.take().is_none());
        changes.changed(dir, WatchEvent::Rescan, None);
        assert!(changes.take().is_none());
    }
}
