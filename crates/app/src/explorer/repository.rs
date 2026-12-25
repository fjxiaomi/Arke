//! 角标按实际目录共享。活动窗格共用一个扫描任务，最后一次离开时只留下有界的显示快照。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use arke_core::{Entry, Gen, tree};
use gpui::{App, AppContext as _, Context, Entity, Global, Subscription, Task, WeakEntity};
use parking_lot::Mutex;

use super::{Explorer, spawn_thread};
use crate::settings::GlobalSettings;

mod scan;
mod watch;
pub(super) use scan::Status;
use scan::{Batch, Job, Worker};
use watch::Changes;

type Badges = HashMap<Arc<str>, Status>;
type Displayed = Rc<RefCell<Badges>>;
type Visible = Arc<Mutex<HashSet<Arc<str>>>>;

/// 只缓存最近浏览的目录，限制条目总数。磁盘监听和解析后的版本树只属于活跃目录。
struct RepositoryCache {
    active: HashMap<PathBuf, WeakEntity<Folder>>,
    recent: VecDeque<(PathBuf, Displayed)>,
    jobs: flume::Sender<Job>,
}

impl Global for RepositoryCache {}

impl RepositoryCache {
    /// 所有窗格共享两条后台线程。快速切换后尚未执行的任务会在触盘前检查接收端。
    fn new() -> Self {
        let (jobs, pending) = flume::unbounded::<Job>();
        for _ in 0..2 {
            let pending = pending.clone();
            spawn_thread("repository-status", move || {
                while let Ok(job) = pending.recv() {
                    if !job.cancelled() {
                        job.run();
                    }
                }
            });
        }
        Self {
            active: HashMap::new(),
            recent: VecDeque::new(),
            jobs,
        }
    }

    fn open(dir: &Path, cx: &mut App) -> Entity<Folder> {
        if cx.try_global::<Self>().is_none() {
            cx.set_global(Self::new());
        }
        let cache = cx.global_mut::<Self>();
        if let Some(folder) = cache.active.get(dir).and_then(WeakEntity::upgrade) {
            return folder;
        }
        cache.active.retain(|_, weak| weak.upgrade().is_some());
        let recent = &mut cache.recent;
        let badges = recent
            .iter()
            .position(|(path, _)| path == dir)
            .and_then(|i| recent.remove(i))
            .map_or_default(|(_, badges)| badges);
        recent.push_back((dir.to_owned(), Rc::clone(&badges)));
        while recent.len() > 24
            || recent.iter().map(|(_, b)| b.borrow().len()).sum::<usize>() > 100_000
        {
            recent.pop_front();
        }
        let jobs = cache.jobs.clone();
        let folder = cx.new(|cx| Folder::start(dir.to_owned(), badges, jobs, cx));
        cx.global_mut::<Self>()
            .active
            .insert(dir.to_owned(), folder.downgrade());
        folder
    }
}

/// 一次目录访问覆盖多个标签页。后台只发送发生变动的条目，界面线程不遍历磁盘。
struct Folder {
    badges: Displayed,
    visible: Visible,
    changes: Changes,
    _task: Task<()>,
}

impl Folder {
    fn start(
        dir: PathBuf,
        badges: Displayed,
        jobs: flume::Sender<Job>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (changes, wake) = Changes::new();
        let visible = Visible::default();
        let mut worker = Worker::new(dir, changes.clone(), Arc::clone(&visible));
        let task = cx.spawn(async move |this, cx| {
            // 等首帧交出可见项，再按优先级分批返回。后续复查只处理监听器合并后的路径。
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
            loop {
                let started = Instant::now();
                let (tx, rx) = flume::bounded(8);
                if jobs.send(Job::new(worker, tx)).is_err() {
                    return;
                }
                let delay = loop {
                    let Ok(batch) = rx.recv_async().await else {
                        return;
                    };
                    match batch {
                        Batch::Progress(items) => {
                            if this
                                .update(cx, |folder, cx| {
                                    folder.badges.borrow_mut().extend(items);
                                    cx.notify();
                                })
                                .is_err()
                            {
                                return;
                            }
                        }
                        Batch::Done(next, result, delay) => {
                            worker = next;
                            if this
                                .update(cx, |folder, cx| {
                                    if let Some(result) = result {
                                        result.apply(&mut folder.badges.borrow_mut());
                                        cx.notify();
                                    }
                                })
                                .is_err()
                            {
                                return;
                            }
                            break delay;
                        }
                    }
                };
                // 监听事件先于兜底计时器到达时取消计时；高频写入按上一轮耗时限速。
                let elapsed = started.elapsed();
                let refresh = worker.changes.clone();
                let timer = cx.background_executor().timer(delay);
                let fallback = cx.background_executor().spawn(async move {
                    timer.await;
                    refresh.all();
                });
                if wake.recv_async().await.is_err() {
                    return;
                }
                drop(fallback);
                cx.background_executor()
                    .timer(elapsed.clamp(Duration::from_millis(100), Duration::from_millis(800)))
                    .await;
                while wake.try_recv().is_ok() {}
            }
        });
        Self {
            badges,
            visible,
            changes,
            _task: task,
        }
    }
}

/// 窗格只订阅正在显示的目录，收起子树或切换路径后自动解除订阅。
struct Listing {
    _folder: Entity<Folder>,
    _subscription: Subscription,
    badges: Displayed,
    visible: Visible,
    changes: Changes,
}

#[derive(Default)]
pub(super) struct RepositoryState {
    dir: Option<PathBuf>,
    generation: Option<Gen>,
    levels: HashMap<Arc<str>, Listing>,
    tree_revision: Option<u64>,
    searching: bool,
}

impl RepositoryState {
    /// 本地目录启用角标时，由增量读取器独占版本状态，避免与名称后的标记重复扫描。
    pub(super) fn active(&self) -> bool {
        self.dir.is_some()
    }

    pub(super) fn status(&self, name: &str) -> Option<Status> {
        let listing = self.levels.get(tree::parent(name).unwrap_or(""))?;
        listing.badges.borrow().get(tree::leaf(name)).copied()
    }

    fn subscribe(&mut self, row: &str, cx: &mut Context<Explorer>) {
        let Some(dir) = &self.dir else { return };
        if self.levels.contains_key(row) {
            return;
        }
        let path = if row.is_empty() {
            dir.clone()
        } else {
            dir.join(row)
        };
        let folder = RepositoryCache::open(&path, cx);
        let subscription = cx.observe(&folder, |_, _, cx| cx.notify());
        let active = folder.read(cx);
        self.levels.insert(
            Arc::from(row),
            Listing {
                badges: Rc::clone(&active.badges),
                visible: Arc::clone(&active.visible),
                changes: active.changes.clone(),
                _folder: folder,
                _subscription: subscription,
            },
        );
    }

    /// 仅登记可见项，不在绘制路径上做文件读写。搜索只订阅屏幕上命中的所在目录。
    pub(super) fn shown<'a>(
        &mut self,
        entries: impl Iterator<Item = &'a Entry>,
        cx: &mut Context<Explorer>,
    ) {
        if self.dir.is_none() {
            return;
        }
        for entry in entries {
            let row = tree::parent(&entry.name).unwrap_or("");
            if self.searching
                && self.levels.len() < 64
                && !row.is_empty()
                && Path::new(row)
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
            {
                self.subscribe(row, cx);
            }
            if let Some(level) = self.levels.get(row) {
                let name = if row.is_empty() {
                    Arc::clone(&entry.name)
                } else {
                    Arc::from(tree::leaf(&entry.name))
                };
                level.visible.lock().insert(name);
            }
        }
    }
}

impl Explorer {
    /// 列表普通变动由文件监听处理。显式重新加载会使版本记录失效，下一轮重新核对。
    pub(super) fn sync_repository(&mut self, cx: &mut Context<Self>) {
        let enabled = cx
            .try_global::<GlobalSettings>()
            .is_some_and(|g| g.0.read(cx).settings.repository_badges);
        if self.repository.dir.is_some()
            && (!enabled || self.current_path() != self.repository.dir.as_deref())
        {
            self.repository = RepositoryState::default();
        }
        if !enabled || self.pending.is_some() {
            return;
        }
        let Some(model) = self.model.as_ref().filter(|m| m.complete) else {
            return;
        };
        if self.repository.dir.is_none() {
            if !self.media_is_local(&model.path, cx) {
                return;
            }
            self.repository.dir = Some(model.path.clone());
            self.repository.subscribe("", cx);
        } else if self.repository.generation != Some(model.generation) {
            for level in self.repository.levels.values() {
                level.changes.all();
            }
        }
        self.repository.generation = Some(model.generation);
        let revision = self.tree_active().then(|| self.tree_revision());
        if self.repository.tree_revision != revision
            || self.repository.searching != self.search.mode
        {
            let expanded: HashSet<_> = if revision.is_some() {
                self.expanded_listings()
                    .map(|(row, _)| Arc::clone(row))
                    .collect()
            } else {
                HashSet::new()
            };
            self.repository
                .levels
                .retain(|row, _| row.is_empty() || expanded.contains(row));
            for row in expanded {
                self.repository.subscribe(&row, cx);
            }
            self.repository.tree_revision = revision;
            self.repository.searching = self.search.mode;
        }
        for level in self.repository.levels.values() {
            level.visible.lock().clear();
        }
    }
}
