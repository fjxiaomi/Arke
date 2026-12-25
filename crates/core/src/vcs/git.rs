// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! 读取 Git 索引、提交树及忽略规则，不执行仓库指定的外部程序。

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ignore::Match;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use sha1::{Digest as _, Sha1};
use sha2::Sha256;

use super::objects::{Objects, backwards};
use super::{
    Folder, Look, Recorded, Stamp, Submodule, Told, Tracked, Tree, Unread, VcsScan, VcsStatus,
    folder_in, is_below, is_records, join, led, nanos_of, read_if_there, split,
};
use crate::entry::{Entry, EntryKind};
use crate::fs::Fs;

/// 按仓库格式保存对象标识。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Oid {
    bytes: [u8; 32],
    long: bool,
}

/// 支持的两种对象标识长度。
const SHA1: usize = 20;
const SHA256: usize = 32;

impl Oid {
    pub(super) fn from_bytes(id: &[u8]) -> Option<Self> {
        let mut bytes = [0; SHA256];
        matches!(id.len(), SHA1 | SHA256).then(|| bytes[..id.len()].copy_from_slice(id))?;
        Some(Self {
            bytes,
            long: id.len() == SHA256,
        })
    }

    pub(super) fn from_hex(hex: &str) -> Option<Self> {
        Self::from_bytes(&crate::format::from_hex(hex.trim())?)
    }

    pub(super) fn bytes(&self) -> &[u8] {
        &self.bytes[..if self.long { SHA256 } else { SHA1 }]
    }

    pub(super) fn hex(&self) -> String {
        crate::format::hex(self.bytes())
    }

    /// 按对应仓库的文件对象格式生成标识。
    pub(super) fn of_blob(like: Self, content: &[u8]) -> Self {
        let mut hasher = BlobHasher::new(like, content.len() as u64);
        hasher.update(content);
        hasher.finish()
    }
}

/// 按块比较文件内容。
pub(super) enum BlobHasher {
    Sha1(Sha1),
    Sha256(Sha256),
}

impl BlobHasher {
    pub(super) fn new(like: Oid, size: u64) -> Self {
        let mut hasher = if like.long {
            Self::Sha256(Sha256::new())
        } else {
            Self::Sha1(Sha1::new())
        };
        hasher.update(format!("blob {size}\0").as_bytes());
        hasher
    }

    pub(super) fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Sha1(hasher) => hasher.update(bytes),
            Self::Sha256(hasher) => hasher.update(bytes),
        }
    }

    pub(super) fn finish(self) -> Oid {
        match self {
            Self::Sha1(hasher) => {
                let mut bytes = [0; SHA256];
                bytes[..SHA1].copy_from_slice(&hasher.finalize());
                Oid { bytes, long: false }
            }
            Self::Sha256(hasher) => Oid {
                bytes: hasher.finalize().into(),
                long: true,
            },
        }
    }
}

/// 构造 Git LFS 指针以比较已下载的大文件。
pub(super) fn lfs_pointer(hash: &[u8], size: u64) -> String {
    format!(
        "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize {size}\n",
        crate::format::hex(hash)
    )
}

/// 解析独立工作树的管理目录。
pub(super) fn records(
    fs: &dyn Fs,
    root: &Path,
    git: PathBuf,
    entry: &Entry,
) -> Result<Option<PathBuf>, Unread> {
    if entry.kind != EntryKind::File {
        return Ok(Some(git));
    }
    let text = fs.read_head(&git, 64 * 1024).map_err(|_why| Unread)?;
    let named = std::str::from_utf8(&text)
        .ok()
        .and_then(|text| text.lines().next()?.strip_prefix("gitdir:"));
    Ok(named.and_then(|named| led(root, root, named.trim())))
}

/// 仅读取指定节的本地配置值。
fn setting(config: &str, section: &str, key: &str) -> Option<String> {
    let mut here = false;
    let mut found = None;
    for line in config.lines().map(str::trim) {
        if let Some(head) = line.strip_prefix('[') {
            here = head
                .split(']')
                .next()
                .is_some_and(|name| name.trim().eq_ignore_ascii_case(section));
        } else if here
            && let Some((name, value)) = line.split_once('=')
            && name.trim().eq_ignore_ascii_case(key)
        {
            found = Some(value.trim().to_ascii_lowercase());
        }
    }
    found
}

/// 同一批目录共享的 Git 记录。
pub(super) struct Repository<'a> {
    /// 工作树根目录。
    root: PathBuf,
    records: PathBuf,
    /// 共用对象、引用与配置的目录。
    shared: PathBuf,
    /// 对象标识字节数。
    width: usize,
    /// 是否比较可执行位。
    runs_known: bool,
    /// 索引内容及写入时间。
    index: Option<(Vec<u8>, Option<i128>)>,
    /// 当前提交及其对象读取器。
    last: Option<(Last, Objects<'a>)>,
}

impl<'a> Repository<'a> {
    /// 识别独立工作树、裸仓库和云端占位符。
    pub(super) fn open(
        fs: &'a dyn Fs,
        root: &Path,
        records: PathBuf,
    ) -> Result<Option<Self>, Unread> {
        let shared = match read_if_there(fs, &records.join("commondir"))? {
            Some(to) => std::str::from_utf8(&to)
                .ok()
                .and_then(|to| led(root, &records, to.trim())),
            None => Some(records.clone()),
        };
        let Some(shared) = shared else {
            return Ok(None);
        };
        let config = read_if_there(fs, &shared.join("config"))?
            .map_or_default(|text| String::from_utf8_lossy(&text).into_owned());
        if shared == records && setting(&config, "core", "bare").is_some_and(|bare| bare == "true")
        {
            return Ok(None);
        }
        let long =
            setting(&config, "extensions", "objectformat").is_some_and(|kind| kind == "sha256");
        let width = if long { SHA256 } else { SHA1 };
        let runs_known =
            cfg!(unix) && setting(&config, "core", "filemode").is_none_or(|value| value != "false");
        let at = records.join("index");
        let index = match fs.stat(&at) {
            Ok(entry) if entry.is_cloud_placeholder() => return Ok(None),
            Ok(entry) => {
                let bytes = fs.read(&at, u64::MAX).map_err(|_why| Unread)?;
                Some((bytes, entry.modified.map(nanos_of)))
            }
            Err(err) if err.kind() == ErrorKind::NotFound => None,
            Err(_) => return Err(Unread),
        };
        let last = match last_commit(fs, root, &records, &shared, &config) {
            Some(last) => {
                let Some(objects) = Objects::open(fs, root, shared.join("objects"), width) else {
                    return Ok(None);
                };
                Some((last, objects))
            }
            None => None,
        };
        Ok(Some(Self {
            root: root.to_path_buf(),
            records,
            shared,
            width,
            runs_known,
            index,
            last,
        }))
    }

    /// 确认是否可复用当前仓库记录。
    pub(super) fn is(&self, root: &Path, records: &Path) -> bool {
        self.root == root && self.records == records
    }

    pub(super) fn scan(
        &mut self,
        look: &mut Look<'_>,
        dir: &Path,
        below: &str,
        entries: &[Entry],
        told: &mut dyn FnMut(Told<'_>),
    ) -> Result<Option<VcsScan>, Unread> {
        let Some(mut index) = self.index(look, below) else {
            return Ok(None);
        };
        if (look.stale)() {
            return Err(Unread);
        }
        // 提交树不可读时不把未核实的条目标绿。
        let compared = self.last.as_mut().and_then(|(last, objects)| {
            let mut commit = Commit {
                look,
                objects,
                known: &index.known,
            };
            commit.compare(&mut index.tree, below, *last)
        });
        look.sure = compared.is_some();
        let rules = super::Matcher::git(look, dir, &self.shared);
        let mut scan = VcsScan {
            records: Some(self.records.clone()),
            ..VcsScan::default()
        };
        look.marks(&index.tree, (dir, below), entries, &mut scan, &rules, told)
            .ok_or(Unread)?;
        if look.compared.badges && look.sure {
            look.compared.snapshot = Some(super::Snapshot {
                dir: dir.to_owned(),
                root: look.root.clone(),
                records: self.records.clone(),
                below: below.to_owned(),
                folds: look.folds,
                sure: look.sure,
                tree: index.tree,
                rules: super::Rules::Git(self.shared.clone()),
            });
        }
        Ok(Some(scan))
    }

    /// 只保留请求目录以下的索引记录。
    fn index(&self, look: &Look<'_>, below: &str) -> Option<Index> {
        let Some((bytes, written)) = &self.index else {
            return Some(Index::default());
        };
        let reading = Reading {
            look,
            below,
            width: self.width,
            written: *written,
            runs_known: self.runs_known,
        };
        reading.index(bytes)
    }

    /// 从父目录查看整个仓库或子模块的状态。
    pub(super) fn whole(
        &mut self,
        look: &mut Look<'_>,
        at: Option<Oid>,
    ) -> Result<Option<VcsStatus>, Unread> {
        let head = match &self.last {
            Some((Last::Commit(head), _)) => Some(*head),
            _ => None,
        };
        if let (Some(head), Some(at)) = (head, at)
            && head != at
        {
            return Ok(Some(VcsStatus::Modified));
        }
        let Some(index) = self.index(look, "") else {
            return Ok(None);
        };
        if (look.stale)() {
            return Err(Unread);
        }
        let same = self.last.as_mut().and_then(|(last, objects)| {
            let mut commit = Commit {
                look,
                objects,
                known: &index.known,
            };
            commit.has(&index.tree, *last)
        });
        // 初始仓库尚无可供父项目核对的提交。
        look.sure = same.is_some() && (at.is_none() || head.is_some());
        let known = (same == Some(false)).then_some(VcsStatus::Modified);
        let rules = super::Matcher::git(look, &self.root, &self.shared);
        Ok(look.folder(&index.tree, "", &self.root, known, &rules))
    }
}

/// 当前子树的索引信息。
#[derive(Default)]
struct Index {
    tree: Tree,
    /// 可用于跳过未变化子树的目录对象标识。
    known: HashMap<String, Oid>,
}

struct Reading<'l, 'a> {
    look: &'l Look<'a>,
    /// 限制索引筛选范围。
    below: &'l str,
    width: usize,
    /// 用于排除时间戳不可靠的记录。
    written: Option<i128>,
    runs_known: bool,
}

fn number(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(*bytes.get(at..)?.first_chunk()?))
}

impl Reading<'_, '_> {
    /// 按文件系统的大小写规则匹配路径。
    fn within(&self, path: &[u8]) -> Option<String> {
        // 先按字节筛除大量无关条目。
        let below = self.below.as_bytes();
        let folds = self.look.folds;
        let start = &path[..path.len().min(below.len() + 1)];
        // 非 ASCII 路径需完整处理大小写。
        if !below.is_empty() && (!folds || start.is_ascii()) {
            let (end, folder) = start.split_last()?;
            let same = if folds {
                folder.eq_ignore_ascii_case(below)
            } else {
                folder == below
            };
            if *end != b'/' || !same {
                return None;
            }
        }
        let key = self.look.fold(&String::from_utf8_lossy(path));
        is_below(&key, self.below).then_some(key)
    }

    fn index(&self, bytes: &[u8]) -> Option<Index> {
        bytes.starts_with(b"DIRC").then_some(())?;
        let version = number(bytes, 4)?;
        let count = number(bytes, 8)?;
        if !(2..=4).contains(&version) {
            return None;
        }
        let mut index = Index::default();
        let mut at = 12;
        let mut path = Vec::new();
        for i in 0..count {
            if i % 1024 == 0 && (self.look.stale)() {
                return None;
            }
            let entry = bytes.get(at..)?;
            let mode = number(entry, 24)?;
            let oid = Oid::from_bytes(entry.get(40..40 + self.width)?)?;
            let mut name = 40 + self.width + 2;
            let flags = u16::from_be_bytes(*entry.get(name - 2..)?.first_chunk()?);
            let mut extended = 0;
            if flags & 0x4000 != 0 && version > 2 {
                extended = u16::from_be_bytes(*entry.get(name..)?.first_chunk()?);
                name += 2;
            }
            if version == 4 {
                // 第四版索引使用相对上一条路径的前缀压缩。
                let mut from = entry.get(name..)?.iter().copied();
                let before = from.len();
                let drop = usize::try_from(backwards(|| from.next())?).ok()?;
                name += before - from.len();
                path.truncate(path.len().checked_sub(drop)?);
            } else {
                path.clear();
            }
            let end = name + memchr::memchr(0, entry.get(name..)?)?;
            path.extend_from_slice(&entry[name..end]);
            at += if version == 4 {
                end + 1
            } else {
                // 旧版条目按八字节对齐。
                (end + 8) & !7
            };
            self.keep(&mut index, &path, mode, oid, (flags, extended), entry)?;
        }
        let end = bytes.len().checked_sub(self.width)?;
        while at + 8 <= end {
            let name = &bytes[at..at + 4];
            let len = usize::try_from(number(bytes, at + 4)?).ok()?;
            let content = bytes.get(at + 8..at + 8 + len)?;
            match name {
                b"TREE" => self.known_folders(&mut index, content)?,
                // 分离索引缺少完整内容，停止推断。
                b"link" => return None,
                _ => {}
            }
            at += 8 + len;
        }
        Some(index)
    }

    fn keep(
        &self,
        index: &mut Index,
        path: &[u8],
        mode: u32,
        oid: Oid,
        (flags, extended): (u16, u16),
        entry: &[u8],
    ) -> Option<()> {
        let Some(path) = self.within(path) else {
            return Some(());
        };
        let path = path.trim_end_matches('/');
        let (parent, name) = split(path);
        if path == self.below || path.is_empty() {
            return Some(());
        }
        let folder = folder_in(&mut index.tree, self.below, parent);
        let conflicted = (flags & 0x3000 != 0).then_some(VcsStatus::Conflicted);
        // 处理假定不变与稀疏检出的标记。
        let left_out = extended & 0x4000 != 0;
        let let_be = left_out || flags & 0x8000 != 0;
        match mode & 0o170_000 {
            // 子模块在父仓库中记录提交标识。
            0o160_000 => {
                folder.submodules.insert(
                    name.to_owned(),
                    Submodule {
                        recorded: oid,
                        status: conflicted,
                        let_be,
                        left_out,
                    },
                );
                return Some(());
            }
            // 稀疏检出可省略整个目录。
            0o040_000 => {
                folder.folders.entry(name.to_owned()).or_default();
                index.known.insert(path.to_owned(), oid);
                return Some(());
            }
            _ => {}
        }
        let seconds = i128::from(number(entry, 8)?);
        let nanos = i128::from(number(entry, 12)?);
        let stamp = Stamp {
            nanos: seconds * 1_000_000_000 + nanos,
            // 兼容不同程序写入的时间精度。
            unit: if nanos == 0 { 1_000_000_000 } else { 1 },
        };
        // 索引写入期间的同时间戳不能证明文件未变化。
        let proves = seconds != 0 && self.written.is_some_and(|written| stamp.nanos < written);
        let size = number(entry, 36)?;
        let link = mode & 0o170_000 == 0o120_000;
        folder.files.insert(
            name.to_owned(),
            Tracked {
                // 超过四吉字节时比较低位，零值可能表示未知。
                size: (size != 0).then(|| u64::from(size)),
                stamp: proves.then_some(stamp),
                recorded: Some(Recorded::Blob(oid)),
                runs: (self.runs_known && !link).then_some(mode & 0o100 != 0),
                // 仅登记了添加意图。
                status: conflicted.or_else(|| (extended & 0x2000 != 0).then_some(VcsStatus::Added)),
                link,
                let_be,
                left_out,
            },
        );
        Some(())
    }

    /// 解析目录树缓存，跳过未变的子树。
    fn known_folders(&self, index: &mut Index, mut rest: &[u8]) -> Option<()> {
        // 跟踪前序编码的目录层次。
        let mut above: Vec<(String, u32)> = Vec::new();
        while !rest.is_empty() {
            let end = memchr::memchr(0, rest)?;
            let name = self.look.fold(&String::from_utf8_lossy(&rest[..end]));
            rest = &rest[end + 1..];
            let end = memchr::memchr(b'\n', rest)?;
            let (entries, folders) = std::str::from_utf8(&rest[..end]).ok()?.split_once(' ')?;
            rest = &rest[end + 1..];
            let path = above
                .last()
                .map_or_default(|(parent, _)| join(parent, &name));
            if !entries.starts_with('-') {
                let oid = Oid::from_bytes(rest.get(..self.width)?)?;
                rest = &rest[self.width..];
                if is_below(&path, self.below) {
                    index.known.insert(path.clone(), oid);
                }
            }
            if let Some((_, left)) = above.last_mut() {
                *left = left.checked_sub(1)?;
            }
            above.push((path, folders.parse().ok()?));
            while above.last().is_some_and(|(_, left)| *left == 0) {
                above.pop();
            }
        }
        Some(())
    }
}

/// 当前分支的提交状态。
#[derive(Clone, Copy)]
enum Last {
    /// 尚无提交。
    None,
    Commit(Oid),
}

/// 沿引用查找当前提交，兼容打包引用。
fn last_commit(
    fs: &dyn Fs,
    root: &Path,
    records: &Path,
    shared: &Path,
    config: &str,
) -> Option<Last> {
    let text = |path: &Path| {
        let bytes = fs.read(path, u64::MAX).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    };
    let mut at = text(&records.join("HEAD"))?;
    let mut seen = HashSet::new();
    loop {
        let Some(name) = at.strip_prefix("ref:") else {
            return Oid::from_hex(at.lines().next()?).map(Last::Commit);
        };
        let name = name.trim().to_owned();
        // 不解析独立引用表，避免引用循环。
        if setting(config, "extensions", "refstorage").is_some_and(|kind| kind != "files")
            || !seen.insert(name.clone())
        {
            return None;
        }
        let (own, common) = (led(root, records, &name)?, led(root, shared, &name)?);
        if let Some(found) = text(&own).or_else(|| text(&common)) {
            at = found;
            continue;
        }
        let packed = text(&shared.join("packed-refs")).unwrap_or_default();
        let id = packed.lines().find_map(|line| {
            let (id, of) = line.split_once(' ')?;
            (of == name).then_some(id)
        });
        return match id {
            Some(id) => Oid::from_hex(id).map(Last::Commit),
            None => Some(Last::None),
        };
    }
}

/// 对照提交树识别已暂存变化。
struct Commit<'l, 'a> {
    look: &'l Look<'l>,
    objects: &'l mut Objects<'a>,
    known: &'l HashMap<String, Oid>,
}

/// 提交中单层目录的文件、子目录与子模块。
#[derive(Default)]
struct Committed {
    files: HashMap<String, Oid>,
    folders: HashMap<String, Oid>,
    submodules: HashMap<String, Oid>,
}

impl Commit<'_, '_> {
    fn folder(&mut self, oid: Oid) -> Option<Committed> {
        let mut committed = Committed::default();
        for item in self.objects.tree(oid)? {
            let key = self.look.fold(&item.name);
            let kind = if item.is_folder() {
                &mut committed.folders
            } else if item.is_submodule() {
                &mut committed.submodules
            } else {
                &mut committed.files
            };
            kind.insert(key, item.oid);
        }
        Some(committed)
    }

    /// 将暂存状态合入当前子树。
    fn compare(&mut self, tree: &mut Tree, below: &str, last: Last) -> Option<()> {
        let mut committed = Committed::default();
        if let Last::Commit(last) = last {
            let mut folder = Some(self.objects.tree_of_commit(last)?);
            // 目录对象相同时跳过递归。
            for name in below.split('/').filter(|name| !name.is_empty()) {
                let Some(oid) = folder else { break };
                folder = self.folder(oid)?.folders.remove(name);
            }
            if let Some(oid) = folder {
                if self.known.get(below) == Some(&oid) {
                    return Some(());
                }
                committed = self.folder(oid)?;
            }
        }
        let names: Vec<String> = tree
            .get(below)
            .map_or_default(|here| here.folders.keys().cloned().collect());
        let mut folders = Vec::with_capacity(names.len());
        for name in names {
            let key = join(below, &name);
            // 该目录未检出。
            if !tree.contains_key(&key) {
                continue;
            }
            let status = match committed.folders.get(&name) {
                None => Some(VcsStatus::Added),
                Some(oid) => self
                    .differs(tree, &key, *oid)?
                    .then_some(VcsStatus::Modified),
            };
            folders.push((name, status));
        }
        let here = tree.get_mut(below)?;
        here.folders.extend(folders);
        for (name, tracked) in &mut here.files {
            if tracked.status.is_none() {
                tracked.status = against(tracked, committed.files.get(name));
            }
        }
        for (name, submodule) in &mut here.submodules {
            if submodule.status.is_none() {
                submodule.status = next_to(submodule.recorded, committed.submodules.get(name));
            }
        }
        Some(())
    }

    /// 比较整个索引和最近提交。
    fn has(&mut self, tree: &Tree, last: Last) -> Option<bool> {
        match last {
            Last::None => Some(
                tree.values()
                    .all(|folder| folder.files.is_empty() && folder.submodules.is_empty()),
            ),
            Last::Commit(last) => {
                let top = self.objects.tree_of_commit(last)?;
                self.differs(tree, "", top).map(|differs| !differs)
            }
        }
    }

    /// 用树对象核对指定子目录。
    fn differs(&mut self, tree: &Tree, key: &str, oid: Oid) -> Option<bool> {
        let nothing = Folder::default();
        let mut folders = vec![(key.to_owned(), oid)];
        while let Some((key, oid)) = folders.pop() {
            match self.known.get(&key) {
                Some(known) if *known == oid => continue,
                Some(_) => return Some(true),
                None => {}
            }
            if (self.look.stale)() {
                return None;
            }
            let committed = self.folder(oid)?;
            let here = tree.get(&key).unwrap_or(&nothing);
            let same = here.files.len() == committed.files.len()
                && here.submodules.len() == committed.submodules.len()
                && here
                    .files
                    .iter()
                    .all(|(name, file)| against(file, committed.files.get(name)).is_none())
                && here
                    .submodules
                    .iter()
                    .all(|(name, one)| committed.submodules.get(name) == Some(&one.recorded));
            if !same {
                return Some(true);
            }
            for name in here.folders.keys() {
                let key = join(&key, name);
                match committed.folders.get(name) {
                    Some(oid) => folders.push((key, *oid)),
                    None if tree.contains_key(&key) => return Some(true),
                    None => {}
                }
            }
            if committed
                .folders
                .keys()
                .any(|name| !here.folders.contains_key(name))
            {
                return Some(true);
            }
        }
        Some(false)
    }
}

/// 区分新增和修改。
fn next_to(recorded: Oid, committed: Option<&Oid>) -> Option<VcsStatus> {
    match committed {
        None => Some(VcsStatus::Added),
        Some(oid) => (*oid != recorded).then_some(VcsStatus::Modified),
    }
}

/// 按已提交对象判断文件的暂存状态。
fn against(file: &Tracked, committed: Option<&Oid>) -> Option<VcsStatus> {
    match file.recorded {
        Some(Recorded::Blob(oid)) => next_to(oid, committed),
        _ => None,
    }
}

/// 当前路径生效的忽略规则。
pub(super) struct Ignored {
    /// 父目录被忽略时其未跟踪项也被忽略。
    all: bool,
    /// 仓库私有规则和用户全局规则。
    everywhere: [Gitignore; 2],
    /// 从根目录到当前目录的规则。
    folders: Vec<Arc<Gitignore>>,
    folds: bool,
}

/// 编译单份忽略文件。
fn rules(fs: &dyn Fs, folder: &Path, file: &Path, folds: bool) -> Gitignore {
    let Ok(text) = fs.read(file, u64::MAX) else {
        return Gitignore::empty();
    };
    let mut builder = GitignoreBuilder::new(folder);
    let _ = builder.case_insensitive(folds);
    let text = String::from_utf8_lossy(&text);
    for line in text.trim_start_matches('\u{feff}').lines() {
        // 忽略无效模式。
        let _ = builder.add_line(None, line);
    }
    builder.build().unwrap_or_else(|_| Gitignore::empty())
}

/// 从最近的规则开始判断。
fn decided<'r>(rules: impl Iterator<Item = &'r Gitignore>, path: &Path, is_folder: bool) -> bool {
    for rule in rules {
        match rule.matched(path, is_folder) {
            Match::None => {}
            Match::Ignore(_) => return true,
            Match::Whitelist(_) => return false,
        }
    }
    false
}

impl Ignored {
    pub(super) fn new(look: &Look<'_>, dir: &Path, shared: &Path) -> Self {
        let (fs, root, folds) = (look.fs, look.root.as_path(), look.folds);
        let mut users = GitignoreBuilder::new(root);
        let _ = users.case_insensitive(folds);
        let mut this = Self {
            all: false,
            everywhere: [
                rules(fs, root, &shared.join("info").join("exclude"), folds),
                users.build_global().0,
            ],
            folders: Vec::new(),
            folds,
        };
        let mut from_top: Vec<&Path> = dir
            .ancestors()
            .take_while(|folder| folder.starts_with(root))
            .collect();
        from_top.reverse();
        for folder in from_top {
            if folder != root && this.is(folder, true) {
                this.all = true;
                break;
            }
            this.folders.push(Arc::new(rules(
                fs,
                folder,
                &folder.join(".gitignore"),
                folds,
            )));
        }
        this
    }

    pub(super) fn is(&self, path: &Path, is_folder: bool) -> bool {
        self.all
            || decided(
                self.folders
                    .iter()
                    .rev()
                    .map(AsRef::as_ref)
                    .chain(&self.everywhere),
                path,
                is_folder,
            )
    }

    /// 空目录不算 Git 变化，独立仓库由自身判断。
    pub(super) fn holds_more(&self, fs: &dyn Fs, path: &Path, stale: &dyn Fn() -> bool) -> bool {
        let mut folders = vec![(path.to_path_buf(), self.folders.clone())];
        while let Some((path, mut rules_above)) = folders.pop() {
            if stale() {
                return false;
            }
            let Ok(listing) = fs.read_dir(&path) else {
                continue;
            };
            let entries: Vec<Entry> = listing.flatten().collect();
            if entries.iter().any(|entry| is_records(&entry.name)) {
                continue;
            }
            if entries.iter().any(|entry| &*entry.name == ".gitignore") {
                rules_above.push(Arc::new(rules(
                    fs,
                    &path,
                    &path.join(".gitignore"),
                    self.folds,
                )));
            }
            for entry in entries {
                let path = path.join(&*entry.name);
                let is_folder = entry.kind == EntryKind::Dir;
                if decided(
                    rules_above
                        .iter()
                        .rev()
                        .map(AsRef::as_ref)
                        .chain(&self.everywhere),
                    &path,
                    is_folder,
                ) {
                    continue;
                }
                if !is_folder {
                    return true;
                }
                folders.push((path, rules_above.clone()));
            }
        }
        false
    }
}
