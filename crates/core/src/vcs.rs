// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! 移植自 Arke 0.15.0。只在后台读取本地版本记录，比较元数据与文件内容，按目录汇总角标。

mod git;
mod objects;
mod sqlite;
mod svn;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::io::{ErrorKind, Read as _};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha1::{Digest as _, Sha1};
use sha2::Sha256;

use crate::entry::{Entry, EntryKind};
use crate::fs::Fs;

/// 条目状态按优先级排列，冲突高于其他变更。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VcsStatus {
    /// 受控且未发现变化。
    Unchanged,
    /// 未跟踪且未被忽略。
    Untracked,
    /// 已加入版本控制但尚未提交。
    Added,
    /// 内容、属性或下级条目已变化。
    Modified,
    /// 当前项或其后代需要解决冲突。
    Conflicted,
}

/// 单层目录的扫描结果。
#[derive(Debug, Default)]
pub struct VcsScan {
    /// 管理目录路径，可用于监听暂存与提交。
    pub records: Option<PathBuf>,
    /// 按实际文件名索引的状态。
    pub items: HashMap<Arc<str>, VcsStatus>,
    /// 普通目录下识别到的独立工作副本。
    pub own: Vec<Arc<str>>,
    /// 本轮复用旧结果的子仓库。
    pub same: Vec<Arc<str>>,
    /// 记录暂时不可读，保留上次结果。
    pub unread: Vec<Arc<str>>,
}

/// 扫描前已经掌握的子目录信息。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// 尚未探测。
    New,
    /// 已知是普通目录。
    Plain,
    /// 仓库结果可复用。
    Same,
}

/// 扫描期间可逐批发布的进度。
#[derive(Debug)]
pub enum Told<'a> {
    /// 先公布根目录，便于在耗时的扫描前挂接监听。
    Own(&'a [Arc<str>]),
    /// 单个条目已确认。
    Is(&'a Arc<str>, VcsStatus),
}

/// 缓存同一文件在大小、修改时间和版本记录一致时的内容比对结果。
#[derive(Debug, Default)]
pub struct Compared {
    answers: HashMap<PathBuf, Answer>,
    /// 浏览角标需要汇总新增文件，保留上一轮已解析的记录供文件事件复查。
    badges: bool,
    snapshot: Option<Snapshot>,
}

/// 活跃目录的版本记录。普通写入可复用已解析的树，管理文件变更或监听不完整时必须丢弃。
#[derive(Debug)]
struct Snapshot {
    dir: PathBuf,
    root: PathBuf,
    records: PathBuf,
    below: String,
    folds: bool,
    sure: bool,
    tree: Tree,
    rules: Rules,
}

/// Git 的共用管理目录，或 SVN 数据库中保留大小写的相对路径和受控标志。
#[derive(Debug)]
enum Rules {
    Git(PathBuf),
    Svn(String, bool),
}

impl Compared {
    /// 角标还统计未忽略的新增文件，并缓存当前目录的版本树。
    pub fn for_badges() -> Self {
        Self {
            badges: true,
            ..Self::default()
        }
    }

    /// 只有工作区文件发生变化时才可使用。重新暂存、切换分支等需新建缓存。
    pub fn recheck(
        &mut self,
        fs: &dyn Fs,
        dir: &Path,
        entries: &[Entry],
        stale: &dyn Fn() -> bool,
        told: &mut dyn FnMut(Told<'_>),
    ) -> Option<VcsScan> {
        let snapshot = self.snapshot.take()?;
        if snapshot.dir != dir {
            return None;
        }
        let mut look = Look {
            fs,
            root: snapshot.root.clone(),
            folds: snapshot.folds,
            compared: self,
            stale,
            sure: snapshot.sure,
        };
        let mut scan = VcsScan {
            records: Some(snapshot.records.clone()),
            ..VcsScan::default()
        };
        let rules = snapshot.rules.matcher(&look, dir, &snapshot.records)?;
        look.marks(
            &snapshot.tree,
            (dir, &snapshot.below),
            entries,
            &mut scan,
            &rules,
            told,
        )?;
        self.snapshot = Some(snapshot);
        Some(scan)
    }
}

/// 非受控项须按其所在目录的忽略规则判断，不能把生成目录或空 Git 目录标红。
enum Matcher {
    Git(Box<git::Ignored>, PathBuf),
    Svn(ignore::gitignore::Gitignore, bool, PathBuf),
}

impl Rules {
    fn matcher(&self, look: &Look<'_>, dir: &Path, records: &Path) -> Option<Matcher> {
        Some(match self {
            Self::Git(shared) => Matcher::git(look, dir, shared),
            Self::Svn(folder, present) => {
                let db = sqlite::Database::open(&records.join(svn::DATABASE))?;
                Matcher::Svn(
                    svn::ignored(look, &db, dir, folder),
                    *present,
                    records.to_owned(),
                )
            }
        })
    }
}

impl Matcher {
    fn git(look: &Look<'_>, dir: &Path, shared: &Path) -> Self {
        Self::Git(
            Box::new(git::Ignored::new(look, dir, shared)),
            shared.to_owned(),
        )
    }

    fn untracked(&self, look: &Look<'_>, path: &Path, entry: &Entry) -> bool {
        let folder = entry.kind == EntryKind::Dir;
        match self {
            Self::Git(ignore, _) => {
                !ignore.is(path, folder)
                    && (!folder
                        || (!entry.is_cloud_placeholder()
                            && ignore.holds_more(look.fs, path, look.stale)))
            }
            Self::Svn(ignore, present, _) => *present && !ignore.matched(path, folder).is_ignore(),
        }
    }

    /// 深层目录有多余条目时才加载该层规则，整个目录共用一次匹配器。
    fn below(&self, look: &Look<'_>, dir: &Path) -> Option<Self> {
        match self {
            Self::Git(_, shared) => Some(Self::git(look, dir, shared)),
            Self::Svn(_, _, records) => {
                let db = sqlite::Database::open(&records.join(svn::DATABASE))?;
                let folder = svn::spelled(look, &db, dir, &look.key_of(dir)?)?;
                Some(Self::Svn(
                    svn::ignored(look, &db, dir, &folder),
                    true,
                    records.clone(),
                ))
            }
        }
    }
}

/// 返回工作副本根目录和实际管理目录，供监听器覆盖子目录、独立工作树及其共享引用。
pub fn watch_paths(fs: &dyn Fs, dir: &Path) -> Option<(PathBuf, Vec<PathBuf>)> {
    let (root, records) = working_copy(fs, dir).ok()??;
    let mut paths = Vec::new();
    match records {
        Records::Git(path) => {
            if let Ok(Some(bytes)) = read_if_there(fs, &path.join("commondir"))
                && let Ok(name) = std::str::from_utf8(&bytes)
                && let Some(shared) = led(&root, &path, name.trim())
            {
                paths.push(shared);
            }
            paths.push(path);
        }
        Records::Svn(path) => paths.push(path),
    }
    Some((root, paths))
}

#[derive(Debug)]
struct Answer {
    size: u64,
    modified: Option<SystemTime>,
    recorded: Recorded,
    same: bool,
}

/// 记录暂不可读或任务已取消，不得据此显示为干净。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unread;

/// 工作副本的实际记录位置。
enum Records {
    /// 支持独立工作树的引用文件。
    Git(PathBuf),
    /// SVN 管理目录。
    Svn(PathBuf),
}

/// 排除工作副本内部管理文件。
fn is_records(name: &str) -> bool {
    name.eq_ignore_ascii_case(".git") || name.eq_ignore_ascii_case(".svn")
}

/// 仓库根探测结果。
enum Top {
    None,
    /// 记录路径不允许访问。
    Elsewhere,
    Records(Records),
}

fn top(fs: &dyn Fs, root: &Path) -> Result<Top, Unread> {
    let git = root.join(".git");
    if let Ok(entry) = fs.stat(&git) {
        let records = git::records(fs, root, git, &entry)?;
        return Ok(records.map_or(Top::Elsewhere, |records| {
            Top::Records(Records::Git(records))
        }));
    }
    let svn = root.join(".svn");
    Ok(if fs.stat(&svn.join(svn::DATABASE)).is_ok() {
        Top::Records(Records::Svn(svn))
    } else {
        Top::None
    })
}

/// 避免跟随链接或下载云端占位符。
fn may_be_top(entry: &Entry) -> bool {
    entry.kind == EntryKind::Dir && !entry.is_cloud_placeholder()
}

/// 向上寻找最近的工作副本，排除管理目录。
fn working_copy(fs: &dyn Fs, dir: &Path) -> Result<Option<(PathBuf, Records)>, Unread> {
    if dir
        .components()
        .any(|part| part.as_os_str().to_str().is_some_and(is_records))
    {
        return Ok(None);
    }
    for root in dir.ancestors() {
        match top(fs, root)? {
            Top::None => {}
            Top::Elsewhere => return Ok(None),
            Top::Records(records) => return Ok(Some((root.to_path_buf(), records))),
        }
    }
    Ok(None)
}

/// 汇总整个工作副本，子模块还需核对父项目记录的提交。
fn whole(
    fs: &dyn Fs,
    compared: &mut Compared,
    stale: &dyn Fn() -> bool,
    root: &Path,
    records: Records,
    at: Option<git::Oid>,
) -> Result<Option<VcsStatus>, Unread> {
    let mut look = Look {
        fs,
        root: root.to_path_buf(),
        folds: fs.folds_case(root),
        compared,
        stale,
        sure: true,
    };
    let status = match records {
        Records::Git(records) => match git::Repository::open(fs, root, records)? {
            Some(mut git) => git.whole(&mut look, at)?,
            None => None,
        },
        Records::Svn(_) if at.is_some() => None,
        Records::Svn(records) => svn::whole(&mut look, &records)?,
    };
    // 取消时不发布半成品。
    if stale() { Err(Unread) } else { Ok(status) }
}

/// 仅解析本地或同一卷的引用，避免跟随仓库记录访问任意远程共享。
fn led(root: &Path, from: &Path, named: &str) -> Option<PathBuf> {
    let to = crate::path::normalize(&from.join(named));
    let volume = crate::watches::volume_key;
    if volume(&to) == volume(root) {
        return Some(to);
    }
    let drive = matches!(
        to.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    );
    (drive && !crate::fs::is_network_path(&to)).then_some(to)
}

/// 区分记录不存在与读取失败。
fn read_if_there(fs: &dyn Fs, path: &Path) -> Result<Option<Vec<u8>>, Unread> {
    match fs.read(path, u64::MAX) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Unread),
    }
}

/// 连续读取同一仓库中的多个目录时复用索引和对象读取器。
pub struct Scanner<'a> {
    fs: &'a dyn Fs,
    compared: &'a mut Compared,
    /// 接收者消失时停止读取。
    stale: &'a (dyn Fn() -> bool + Sync),
    /// 最近打开的 Git 仓库。
    git: Option<git::Repository<'a>>,
}

impl<'a> Scanner<'a> {
    /// 调用者负责提供取消检查和内容比较缓存。
    pub fn new(
        fs: &'a dyn Fs,
        compared: &'a mut Compared,
        stale: &'a (dyn Fn() -> bool + Sync),
    ) -> Self {
        Self {
            fs,
            compared,
            stale,
            git: None,
        }
    }

    /// 按名称逐项返回状态，最后返回完整结果。
    pub fn scan(
        &mut self,
        dir: &Path,
        entries: &[Entry],
        seen: &dyn Fn(&Entry) -> Seen,
        told: &mut dyn FnMut(Told<'_>),
    ) -> Result<VcsScan, Unread> {
        if (self.stale)() {
            return Err(Unread);
        }
        match self.inside(dir, entries, told)? {
            Some(scan) => Ok(scan),
            None => self.outside(dir, entries, seen, told),
        }
    }

    /// 仓库外仅探测候选子目录。
    fn outside(
        &mut self,
        dir: &Path,
        entries: &[Entry],
        seen: &dyn Fn(&Entry) -> Seen,
        told: &mut dyn FnMut(Told<'_>),
    ) -> Result<VcsScan, Unread> {
        let mut scan = VcsScan::default();
        let mut found = Vec::new();
        for entry in entries.iter().filter(|entry| may_be_top(entry)) {
            if (self.stale)() {
                return Err(Unread);
            }
            let name = Arc::clone(&entry.name);
            match seen(entry) {
                Seen::Plain => continue,
                Seen::Same => scan.same.push(Arc::clone(&name)),
                Seen::New => {
                    let root = dir.join(&*name);
                    match top(self.fs, &root) {
                        Ok(Top::None | Top::Elsewhere) => continue,
                        Ok(Top::Records(records)) => {
                            found.push((Arc::clone(&name), root, records));
                        }
                        Err(Unread) => scan.unread.push(Arc::clone(&name)),
                    }
                }
            }
            scan.own.push(name);
        }
        if !scan.own.is_empty() {
            told(Told::Own(&scan.own));
        }
        let fs = self.fs;
        let stale = self.stale;
        let mut report = |name: Arc<str>, result| match result {
            Ok(Some(status)) => {
                told(Told::Is(&name, status));
                scan.items.insert(name, status);
            }
            Ok(None) => {}
            Err(Unread) => scan.unread.push(name),
        };
        if found.len() > 1 && self.compared.badges {
            // 同级仓库独立读取，先完成的先发布。两个目录任务最多同时读取四个仓库。
            let pending = parking_lot::Mutex::new(found.into_iter());
            std::thread::scope(|scope| {
                let (tx, rx) = flume::bounded(8);
                for _ in 0..2 {
                    let tx = tx.clone();
                    let queue = &pending;
                    scope.spawn(move || {
                        while !stale() {
                            let Some((name, root, records)) = queue.lock().next() else {
                                break;
                            };
                            let result =
                                whole(fs, &mut Compared::for_badges(), stale, &root, records, None);
                            if tx.send((name, result)).is_err() {
                                break;
                            }
                        }
                    });
                }
                drop(tx);
                while let Ok((name, result)) = rx.recv() {
                    report(name, result);
                }
            });
        } else {
            for (name, root, records) in found {
                if stale() {
                    return Err(Unread);
                }
                report(name, whole(fs, self.compared, stale, &root, records, None));
            }
        }
        if stale() {
            return Err(Unread);
        }
        Ok(scan)
    }

    /// 仓库内由对应读取器生成当前层状态。
    fn inside(
        &mut self,
        dir: &Path,
        entries: &[Entry],
        told: &mut dyn FnMut(Told<'_>),
    ) -> Result<Option<VcsScan>, Unread> {
        let Some((root, records)) = working_copy(self.fs, dir)? else {
            return Ok(None);
        };
        let mut look = Look {
            fs: self.fs,
            folds: self.fs.folds_case(&root),
            root,
            compared: &mut *self.compared,
            stale: self.stale,
            sure: true,
        };
        let Some(below) = look.key_of(dir) else {
            return Ok(None);
        };
        match records {
            Records::Git(records) => {
                self.git = match self.git.take() {
                    Some(git) if git.is(&look.root, &records) => Some(git),
                    _ => git::Repository::open(self.fs, &look.root, records)?,
                };
                let Some(git) = &mut self.git else {
                    return Ok(None);
                };
                git.scan(&mut look, dir, &below, entries, told)
            }
            // 数据库查询失败时沿用之前状态。
            Records::Svn(records) => svn::scan(&mut look, dir, &below, &records, entries, told)
                .map(Some)
                .ok_or(Unread),
        }
    }
}

/// 版本库记录的内容摘要。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Recorded {
    /// 包含对象头的 Git 文件摘要。
    Blob(git::Oid),
    /// SVN 原始内容摘要。
    Plain([u8; 20]),
}

/// 按原始记录精度比较时间戳。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    nanos: i128,
    unit: i128,
}

impl Stamp {
    fn is(self, modified: SystemTime) -> bool {
        nanos_of(modified).div_euclid(self.unit) == self.nanos.div_euclid(self.unit)
    }
}

/// 统一为相对纪元的纳秒数。
fn nanos_of(time: SystemTime) -> i128 {
    let whole = |time: Duration| i128::try_from(time.as_nanos()).unwrap_or(i128::MAX);
    time.duration_since(UNIX_EPOCH)
        .map_or_else(|before| -whole(before.duration()), whole)
}

/// 受控文件的比较依据。
#[derive(Debug)]
struct Tracked {
    /// 已知未变化时的大小。
    size: Option<u64>,
    /// 可靠的修改时间。
    stamp: Option<Stamp>,
    /// 无法获取时不凭空推断内容。
    recorded: Option<Recorded>,
    /// 仅在文件系统支持且仓库启用时比较可执行位。
    runs: Option<bool>,
    /// 版本记录已确认的状态。
    status: Option<VcsStatus>,
    /// 链接可能被检出为普通文件。
    link: bool,
    /// 跳过用户指定不参与比较的文件。
    let_be: bool,
    /// 稀疏检出允许缺失。
    left_out: bool,
}

/// 子模块及父仓库记录的提交。
#[derive(Debug)]
struct Submodule {
    recorded: git::Oid,
    /// 状态含义与受控文件相同。
    status: Option<VcsStatus>,
    let_be: bool,
    left_out: bool,
}

/// 版本记录中的一层目录，以规范化后的名称为键。
#[derive(Debug, Default)]
struct Folder {
    files: HashMap<String, Tracked>,
    /// 子目录及其已知状态。
    folders: HashMap<String, Option<VcsStatus>>,
    submodules: HashMap<String, Submodule>,
    /// SVN 目录本身也受控。
    versioned: bool,
    /// 更新不完整时禁止显示绿色。
    partial: bool,
}

/// 先通过大小和时间决定是否需要读取内容。
enum Glance {
    Is(Option<VcsStatus>),
    /// 需进一步核对内容。
    Read(Recorded),
}

/// 按目录遍历时延后内容比较和子模块扫描。
struct Walk<'t> {
    /// 至少有一个受控条目。
    any: bool,
    /// 所有相关记录都可信。
    sure: bool,
    /// 尚未遍历的目录。
    folders: Vec<(String, PathBuf)>,
    /// 先完成低成本的元数据比对。
    files: Vec<(PathBuf, Entry, Recorded)>,
    submodules: Vec<(PathBuf, &'t Submodule)>,
}

/// 缺失条目对目录状态的影响。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Missing {
    /// 稀疏检出中允许缺失的条目。
    LeftOut,
    Unknown,
    Change,
}

/// 子模块可用性。
enum Inner {
    /// 尚未取回子模块。
    Absent,
    Is(Option<VcsStatus>),
}

/// 记录路径使用斜杠分隔。
type Tree = HashMap<String, Folder>;

/// 拼接版本记录的相对路径。
fn join(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}/{name}")
    }
}

/// 按路径分量判断所属子树。
fn is_below(path: &str, below: &str) -> bool {
    below.is_empty()
        || path
            .strip_prefix(below)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// 拆分父目录和条目名称。
fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// 沿父链建立缺失的目录节点。
fn folder_in<'t>(tree: &'t mut Tree, base: &str, folder: &str) -> &'t mut Folder {
    if !tree.contains_key(folder) {
        tree.insert(folder.to_owned(), Folder::default());
        let mut at = folder;
        while at != base {
            let (parent, name) = split(at);
            // 遇到已有祖先即可停止。
            let known = tree.contains_key(parent);
            tree.entry(parent.to_owned())
                .or_default()
                .folders
                .entry(name.to_owned())
                .or_default();
            if known {
                break;
            }
            at = parent;
        }
    }
    tree.entry(folder.to_owned()).or_default()
}

/// 单次工作副本扫描的环境。
struct Look<'a> {
    fs: &'a dyn Fs,
    /// 工作副本根路径。
    root: PathBuf,
    /// 按文件系统规则处理大小写。
    folds: bool,
    compared: &'a mut Compared,
    stale: &'a dyn Fn() -> bool,
    /// 未能确认暂存状态时不能断言无变化。
    sure: bool,
}

impl Look<'_> {
    /// 生成用于比较的名称。
    fn fold(&self, name: &str) -> String {
        if self.folds {
            name.to_lowercase()
        } else {
            name.to_owned()
        }
    }

    /// 将磁盘路径转为版本树相对键。
    fn key_of(&self, dir: &Path) -> Option<String> {
        let below = dir.strip_prefix(&self.root).ok()?;
        let parts: Option<Vec<String>> = below
            .components()
            .map(|part| part.as_os_str().to_str().map(|name| self.fold(name)))
            .collect();
        Some(parts?.join("/"))
    }

    /// 仅在记录完整时允许标绿。
    fn unchanged(&self) -> Option<VcsStatus> {
        self.sure.then_some(VcsStatus::Unchanged)
    }

    /// 先比较元数据，必要时读取文件。
    fn file(&mut self, path: &Path, entry: &Entry, tracked: &Tracked) -> Option<VcsStatus> {
        match self.glance(entry, tracked) {
            Glance::Is(status) => status,
            Glance::Read(recorded) => self.content(path, entry, recorded),
        }
    }

    fn glance(&self, entry: &Entry, tracked: &Tracked) -> Glance {
        const CHANGED: Glance = Glance::Is(Some(VcsStatus::Modified));
        if tracked.status.is_some() || tracked.let_be {
            return Glance::Is(tracked.status);
        }
        let dated = matches!(
            (tracked.stamp, entry.modified),
            (Some(stamp), Some(modified)) if stamp.is(modified)
        );
        match entry.kind {
            // 文件类型变化需要单独判断。
            EntryKind::Link { .. } => {
                let same = tracked.link && dated;
                return Glance::Is(self.unchanged().filter(|_| same));
            }
            EntryKind::Dir => return CHANGED,
            EntryKind::File => {}
        }
        if let Some(runs) = tracked.runs
            && entry.mode != 0
            && (entry.mode & 0o100 != 0) != runs
        {
            return CHANGED;
        }
        // Git 大文件大小比较只使用低位。
        let size = match tracked.recorded {
            Some(Recorded::Blob(_)) => entry.size & u64::from(u32::MAX),
            Some(Recorded::Plain(_)) | None => entry.size,
        };
        if tracked.size.is_some_and(|recorded| recorded != size) {
            return CHANGED;
        }
        if dated {
            return Glance::Is(self.unchanged());
        }
        // 不为比较而下载云端文件。
        if entry.is_cloud_placeholder() {
            return Glance::Is(None);
        }
        tracked.recorded.map_or(CHANGED, Glance::Read)
    }

    /// 按时间、大小和记录摘要复用比对结果。
    fn content(&mut self, path: &Path, entry: &Entry, recorded: Recorded) -> Option<VcsStatus> {
        let known = self.compared.answers.get(path).filter(|known| {
            known.size == entry.size
                && known.modified == entry.modified
                && known.recorded == recorded
        });
        let same = if let Some(known) = known {
            known.same
        } else {
            // 内容不完整时不写入缓存。
            let same = self.same_content(path, entry.size, recorded)?;
            if self.compared.answers.len() >= 32768 {
                self.compared.answers.clear();
            }
            self.compared.answers.insert(
                path.to_path_buf(),
                Answer {
                    size: entry.size,
                    modified: entry.modified,
                    recorded,
                    same,
                },
            );
            same
        };
        if same {
            self.unchanged()
        } else {
            Some(VcsStatus::Modified)
        }
    }

    /// 兼容行尾转换和 Git LFS 指针。
    fn same_content(&self, path: &Path, size: u64, recorded: Recorded) -> Option<bool> {
        let (as_is, line_ends) = self.hash(path, size, recorded, false)?;
        if as_is == recorded {
            return Some(true);
        }
        if line_ends > 0 {
            let (plain, _) = self.hash(path, size.checked_sub(line_ends)?, recorded, true)?;
            if plain == recorded {
                return Some(true);
            }
        }
        if let Recorded::Blob(oid) = recorded {
            let mut whole = Sha256::new();
            self.each_piece(path, |piece| whole.update(piece))?;
            let pointer = git::lfs_pointer(&whole.finalize(), size);
            return Some(git::Oid::of_blob(oid, pointer.as_bytes()) == oid);
        }
        Some(false)
    }

    /// 分块读取并检查取消状态。
    fn each_piece(&self, path: &Path, mut each: impl FnMut(&[u8])) -> Option<()> {
        let mut file = self.fs.open_sequential(path).ok()?;
        let mut piece = vec![0; 256 * 1024];
        loop {
            if (self.stale)() {
                return None;
            }
            match file.read(&mut piece) {
                Ok(0) => return Some(()),
                Ok(n) => each(&piece[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
    }

    /// 按记录格式处理文件内容与行尾。
    fn hash(&self, path: &Path, size: u64, like: Recorded, plain: bool) -> Option<(Recorded, u64)> {
        let mut hasher = Hasher::new(like, size);
        let mut line_ends = 0;
        // 块末的回车需等到下一块才能判断。
        let mut held = false;
        self.each_piece(path, |piece| {
            let mut from = 0;
            if held {
                held = false;
                if piece[0] == b'\n' {
                    line_ends += 1;
                } else if plain {
                    hasher.update(b"\r");
                }
            }
            for at in memchr::memchr_iter(b'\r', piece) {
                match piece.get(at + 1) {
                    Some(b'\n') => {
                        line_ends += 1;
                        if plain {
                            hasher.update(&piece[from..at]);
                            from = at + 1;
                        }
                    }
                    Some(_) => {}
                    None => {
                        held = true;
                        if plain {
                            hasher.update(&piece[from..at]);
                            from = at + 1;
                        }
                    }
                }
            }
            hasher.update(&piece[from..]);
        })?;
        if held && plain {
            hasher.update(b"\r");
        }
        Some((hasher.finish(), line_ends))
    }

    /// 优先检查冲突，再按成本从低到高核对目录内容。
    fn folder(
        &mut self,
        tree: &Tree,
        key: &str,
        path: &Path,
        known: Option<VcsStatus>,
        rules: &Matcher,
    ) -> Option<VcsStatus> {
        let recorded = worst_recorded(tree, key).max(known);
        match recorded {
            Some(VcsStatus::Conflicted) => return recorded,
            // 已整体新增的目录无需再比较内容。
            _ if known == Some(VcsStatus::Added) => return known,
            Some(_) => return Some(VcsStatus::Modified),
            None => {}
        }
        // 空仓库在完成扫描且记录可靠时也可显示绿色。
        if self.compared.badges && key.is_empty() && tree.is_empty() && self.sure {
            let listing = self.fs.read_dir(path).ok()?;
            for entry in listing {
                let entry = entry.ok()?;
                if !is_records(&entry.name)
                    && rules.untracked(self, &path.join(&*entry.name), &entry)
                {
                    return Some(VcsStatus::Modified);
                }
            }
            return Some(VcsStatus::Unchanged);
        }
        let mut walk = Walk {
            any: self.compared.badges && key.is_empty(),
            sure: self.sure,
            folders: vec![(key.to_owned(), path.to_path_buf())],
            files: Vec::new(),
            submodules: Vec::new(),
        };
        while let Some((key, path)) = walk.folders.pop() {
            if (self.stale)() {
                return None;
            }
            if self.finds_change(tree, &key, &path, &mut walk, rules) {
                return Some(VcsStatus::Modified);
            }
        }
        for (path, entry, recorded) in std::mem::take(&mut walk.files) {
            if (self.stale)() {
                return None;
            }
            match self.content(&path, &entry, recorded) {
                Some(VcsStatus::Unchanged) => walk.any = true,
                Some(_) => return Some(VcsStatus::Modified),
                None => walk.sure = false,
            }
        }
        for (path, submodule) in std::mem::take(&mut walk.submodules) {
            if (self.stale)() {
                return None;
            }
            match self.submodule(&path, submodule) {
                Ok(Inner::Absent) => {}
                Ok(Inner::Is(Some(VcsStatus::Unchanged))) => walk.any = true,
                Ok(Inner::Is(Some(_))) => return Some(VcsStatus::Modified),
                Ok(Inner::Is(None)) | Err(Unread) => walk.sure = false,
            }
        }
        (walk.any && walk.sure).then_some(VcsStatus::Unchanged)
    }

    /// 比较一层的受控条目，未跟踪项按该层忽略规则处理。
    fn finds_change<'t>(
        &self,
        tree: &'t Tree,
        key: &str,
        path: &Path,
        walk: &mut Walk<'t>,
        rules: &Matcher,
    ) -> bool {
        let (Some(folder), Ok(listing)) = (tree.get(key), self.fs.read_dir(path)) else {
            walk.sure = false;
            return false;
        };
        walk.any |= folder.versioned;
        walk.sure &= !folder.partial;
        let mut whole = true;
        let mut here: HashMap<String, Entry> = listing
            .inspect(|entry| whole &= entry.is_ok())
            .flatten()
            .map(|entry| (self.fold(&entry.name), entry))
            .collect();
        // 目录读取不完整时不能把未列出的文件判为删除。
        let gone = |missing: Missing| if whole { missing } else { Missing::Unknown };
        for (name, tracked) in &folder.files {
            let found = match here.remove(name) {
                Some(entry) => match self.glance(&entry, tracked) {
                    Glance::Is(Some(VcsStatus::Unchanged)) => {
                        walk.any = true;
                        continue;
                    }
                    Glance::Is(Some(_)) => Missing::Change,
                    Glance::Is(None) => Missing::Unknown,
                    Glance::Read(recorded) => {
                        walk.files.push((path.join(&*entry.name), entry, recorded));
                        continue;
                    }
                },
                None => gone(missing(tracked.let_be, tracked.left_out)),
            };
            if found == Missing::Change {
                return true;
            }
            walk.sure &= found == Missing::LeftOut;
        }
        for name in folder.folders.keys() {
            let key = join(key, name);
            let found = match here.remove(name) {
                Some(entry) if entry.kind == EntryKind::Dir => {
                    walk.folders.push((key, path.join(&*entry.name)));
                    continue;
                }
                Some(_) => Missing::Unknown,
                None => gone(missing_folder(tree, &key)),
            };
            if found == Missing::Change {
                return true;
            }
            walk.sure &= found == Missing::LeftOut;
        }
        for (name, submodule) in &folder.submodules {
            let found = match here.remove(name) {
                Some(entry) if may_be_top(&entry) => {
                    walk.submodules.push((path.join(&*entry.name), submodule));
                    continue;
                }
                Some(_) => Missing::Unknown,
                None => gone(missing(submodule.let_be, submodule.left_out)),
            };
            if found == Missing::Change {
                return true;
            }
            walk.sure &= found == Missing::LeftOut;
        }
        if self.compared.badges {
            here.retain(|_, entry| !is_records(&entry.name));
            if !here.is_empty() {
                let Some(local) = rules.below(self, path) else {
                    walk.sure = false;
                    return false;
                };
                return here
                    .values()
                    .any(|entry| local.untracked(self, &path.join(&*entry.name), entry));
            }
        }
        false
    }

    /// 核对父仓库指定的提交及子模块内部状态。
    fn submodule(&mut self, path: &Path, submodule: &Submodule) -> Result<Inner, Unread> {
        if submodule.status.is_some() || submodule.let_be {
            return Ok(Inner::Is(submodule.status));
        }
        let records = match top(self.fs, path)? {
            Top::None => return Ok(Inner::Absent),
            Top::Elsewhere => return Ok(Inner::Is(None)),
            Top::Records(records) => records,
        };
        let at = Some(submodule.recorded);
        let status = whole(self.fs, self.compared, self.stale, path, records, at)?;
        Ok(Inner::Is(status.filter(|status| {
            self.sure || *status != VcsStatus::Unchanged
        })))
    }

    /// 识别未在父仓库登记的独立工作副本。
    fn another(&mut self, path: &Path, entry: &Entry) -> Result<Option<Inner>, Unread> {
        if !may_be_top(entry) {
            return Ok(None);
        }
        let records = match top(self.fs, path)? {
            Top::None => return Ok(None),
            Top::Elsewhere => return Ok(Some(Inner::Is(None))),
            Top::Records(records) => records,
        };
        let status = whole(self.fs, self.compared, self.stale, path, records, None)?;
        Ok(Some(Inner::Is(status)))
    }

    /// 仅对传入的条目生成状态，支持按变动路径增量复查。
    fn marks(
        &mut self,
        tree: &Tree,
        (dir, below): (&Path, &str),
        entries: &[Entry],
        scan: &mut VcsScan,
        rules: &Matcher,
        told: &mut dyn FnMut(Told<'_>),
    ) -> Option<()> {
        let nothing = Folder::default();
        let folder = tree.get(below).unwrap_or(&nothing);
        for entry in entries.iter().filter(|entry| !is_records(&entry.name)) {
            if (self.stale)() {
                return None;
            }
            let key = self.fold(&entry.name);
            let path = dir.join(&*entry.name);
            let status = if let Some(tracked) = folder.files.get(&key) {
                self.file(&path, entry, tracked)
            } else if let Some(known) = folder.folders.get(&key) {
                if entry.kind == EntryKind::Dir {
                    self.folder(tree, &join(below, &key), &path, *known, rules)
                } else {
                    None
                }
            } else {
                let inner = match folder.submodules.get(&key) {
                    Some(submodule) if may_be_top(entry) => {
                        self.submodule(&path, submodule).map(Some)
                    }
                    Some(submodule) => Ok(Some(Inner::Is(submodule.status))),
                    None => self.another(&path, entry),
                };
                match inner {
                    Ok(Some(Inner::Is(status))) => status,
                    Ok(Some(Inner::Absent)) => None,
                    Ok(None) => rules
                        .untracked(self, &path, entry)
                        .then_some(VcsStatus::Untracked),
                    Err(Unread) => {
                        scan.unread.push(Arc::clone(&entry.name));
                        None
                    }
                }
            };
            // 取消时丢弃未完成结果。
            if (self.stale)() {
                return None;
            }
            if let Some(status) = status {
                told(Told::Is(&entry.name, status));
                scan.items.insert(Arc::clone(&entry.name), status);
            }
        }
        Some(())
    }
}

/// 先汇总版本树内已记录的冲突，防止普通变化提前结束扫描。
fn worst_recorded(tree: &Tree, key: &str) -> Option<VcsStatus> {
    let mut worst = None;
    let mut folders = vec![key.to_owned()];
    while let Some(key) = folders.pop() {
        let Some(folder) = tree.get(&key) else {
            continue;
        };
        for tracked in folder.files.values() {
            worst = worst.max(tracked.status);
        }
        for submodule in folder.submodules.values() {
            worst = worst.max(submodule.status);
        }
        for (name, known) in &folder.folders {
            worst = worst.max(*known);
            folders.push(join(&key, name));
        }
    }
    worst
}

/// 判断缺失是否为真实删除。
const fn missing(let_be: bool, left_out: bool) -> Missing {
    match (let_be, left_out) {
        (false, _) => Missing::Change,
        (true, true) => Missing::LeftOut,
        (true, false) => Missing::Unknown,
    }
}

/// 汇总整个缺失目录内的检出规则。
fn missing_folder(tree: &Tree, key: &str) -> Missing {
    let mut worst = Missing::LeftOut;
    let mut folders = vec![key.to_owned()];
    while let Some(key) = folders.pop() {
        let Some(folder) = tree.get(&key) else {
            continue;
        };
        if folder.versioned {
            worst = worst.max(Missing::Unknown);
        }
        let files = folder.files.values().map(|one| (one.let_be, one.left_out));
        let submodules = folder.submodules.values();
        let submodules = submodules.map(|one| (one.let_be, one.left_out));
        for (let_be, left_out) in files.chain(submodules) {
            worst = worst.max(missing(let_be, left_out));
        }
        if worst == Missing::Change {
            break;
        }
        folders.extend(folder.folders.keys().map(|name| join(&key, name)));
    }
    worst
}

/// 根据版本记录选用对应的内容比较方式。
enum Hasher {
    Blob(git::BlobHasher),
    Plain(Sha1),
}

impl Hasher {
    fn new(like: Recorded, size: u64) -> Self {
        match like {
            Recorded::Blob(oid) => Self::Blob(git::BlobHasher::new(oid, size)),
            Recorded::Plain(_) => Self::Plain(Sha1::new()),
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Blob(hasher) => hasher.update(bytes),
            Self::Plain(hasher) => hasher.update(bytes),
        }
    }

    fn finish(self) -> Recorded {
        match self {
            Self::Blob(hasher) => Recorded::Blob(hasher.finish()),
            Self::Plain(hasher) => Recorded::Plain(hasher.finalize().into()),
        }
    }
}
