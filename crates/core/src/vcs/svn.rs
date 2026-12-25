// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! 只读解析 SVN 1.7 及以上版本的工作副本数据库。

use std::collections::HashMap;
use std::path::Path;

use ignore::gitignore::{Gitignore, GitignoreBuilder};

use super::sqlite::{Database, Row};
use super::{
    Look, Recorded, Stamp, Told, Tracked, Tree, Unread, VcsScan, VcsStatus, folder_in, split,
};
use crate::entry::Entry;

/// 管理目录中的数据库文件。
pub(super) const DATABASE: &str = "wc.db";

/// 默认忽略规则。
const IGNORED: &str = "*.o *.lo *.la *.al .libs *.so *.so.[0-9]* *.a *.pyc *.pyo __pycache__ \
                       *.rej *~ #*# .#* .*.swp .DS_Store [Tt]humbs.db";

/// 使用路径范围查询当前子树，避免读取无关目录。
macro_rules! below {
    ($select:literal, $from:literal, $rest:literal) => {
        text(concat!(
            "SELECT ",
            $select,
            " FROM ",
            $from,
            " WHERE local_relpath = ?1 OR (local_relpath >= ?2 AND (?3 = '' OR local_relpath < ?3)) ",
            $rest,
            "\0"
        ))
    };
}

/// 查询字符串以零结尾。
const fn text(query: &'static str) -> &'static std::ffi::CStr {
    match std::ffi::CStr::from_bytes_with_nul(query.as_bytes()) {
        Ok(query) => query,
        Err(_) => c"",
    }
}

/// 按操作层次排序，以最高层的变更为准。
const NODES: &std::ffi::CStr = below!(
    "local_relpath, op_depth, presence, kind, translated_size, last_mod_time, checksum, properties",
    "nodes",
    "ORDER BY local_relpath, op_depth"
);
/// 属性修改与冲突记录。
const ACTUAL: &std::ffi::CStr = below!(
    "local_relpath, conflict_data IS NOT NULL, properties",
    "actual_node",
    ""
);
/// 旧版工作副本的冲突字段。
const ACTUAL_17: &std::ffi::CStr = below!(
    "local_relpath, conflict_old IS NOT NULL OR conflict_new IS NOT NULL OR \
     conflict_working IS NOT NULL OR prop_reject IS NOT NULL OR tree_conflict_data IS NOT NULL, \
     properties",
    "actual_node",
    ""
);
/// 查询目录及其祖先的属性。
const PROPERTIES: &std::ffi::CStr = c"SELECT local_relpath, properties FROM (\
     SELECT local_relpath, op_depth, properties FROM nodes \
     UNION ALL SELECT local_relpath, 1000000, properties FROM actual_node \
     WHERE properties IS NOT NULL) \
     WHERE local_relpath = ?1 ORDER BY op_depth";

#[derive(Clone, Copy, PartialEq, Eq)]
enum NodeKind {
    Folder,
    File,
    /// 跳过平台相关的链接替代文件。
    Link,
}

/// 合并一条路径的多层记录。
struct Node {
    kind: NodeKind,
    /// 排除已删除或未检出的条目。
    present: bool,
    /// 更新曾被中断。
    incomplete: bool,
    /// 相对已提交版本的新增或删除。
    differs: bool,
    size: Option<u64>,
    stamp: Option<Stamp>,
    recorded: Option<Recorded>,
}

/// 指定目录的工作副本记录。
struct Known {
    database: Database,
    /// 数据库保留的路径拼写。
    folder: String,
    tree: Tree,
    /// 目录自身的已知状态。
    itself: Option<VcsStatus>,
    /// 该目录是否受控。
    present: bool,
}

/// 汇总整个工作副本。
pub(super) fn whole(look: &mut Look<'_>, records: &Path) -> Result<Option<VcsStatus>, Unread> {
    let root = look.root.clone();
    let known = read(look, &root, "", records).ok_or(Unread)?;
    let rules = super::Matcher::Svn(
        ignored(look, &known.database, &root, ""),
        known.present,
        records.to_owned(),
    );
    Ok(look.folder(&known.tree, "", &root, known.itself, &rules))
}

pub(super) fn scan(
    look: &mut Look<'_>,
    dir: &Path,
    below: &str,
    records: &Path,
    entries: &[Entry],
    told: &mut dyn FnMut(Told<'_>),
) -> Option<VcsScan> {
    let known = read(look, dir, below, records)?;
    let ignored = ignored(look, &known.database, dir, &known.folder);
    let mut scan = VcsScan {
        records: Some(records.to_path_buf()),
        ..VcsScan::default()
    };
    look.marks(
        &known.tree,
        (dir, below),
        entries,
        &mut scan,
        &super::Matcher::Svn(ignored, known.present, records.to_owned()),
        told,
    )?;
    if look.compared.badges {
        look.compared.snapshot = Some(super::Snapshot {
            dir: dir.to_owned(),
            root: look.root.clone(),
            records: records.to_owned(),
            below: below.to_owned(),
            folds: look.folds,
            sure: look.sure,
            tree: known.tree,
            rules: super::Rules::Svn(known.folder, known.present),
        });
    }
    Some(scan)
}

/// 读取指定目录的节点、冲突和属性变更。
fn read(look: &Look<'_>, dir: &Path, below: &str, records: &Path) -> Option<Known> {
    let database = Database::open(&records.join(DATABASE))?;
    // 按数据库实际大小写定位子树。
    let folder = spelled(look, &database, dir, below)?;
    let (from, to) = if folder.is_empty() {
        (String::new(), String::new())
    } else {
        (format!("{folder}/"), format!("{folder}0"))
    };
    let words = [folder.as_str(), &from, &to];
    let mut nodes: HashMap<String, Node> = HashMap::new();
    database.rows(NODES, &words, |row| {
        if (look.stale)() {
            return None;
        }
        let key = look.fold(row.text(0)?);
        let before = nodes.remove(&key);
        nodes.insert(key, node(row, before.as_ref())?);
        Some(())
    })?;
    let mut tree = Tree::new();
    let mut itself = None;
    for (path, node) in &nodes {
        if !node.present {
            continue;
        }
        if node.kind == NodeKind::Folder {
            let folder = folder_in(&mut tree, below, path);
            folder.versioned = true;
            folder.partial = node.incomplete;
        }
        if path == below {
            continue;
        }
        let (parent, name) = split(path);
        let status = node.differs.then_some(VcsStatus::Added);
        let parent = folder_in(&mut tree, below, parent);
        if node.kind == NodeKind::Folder {
            *parent.folders.entry(name.to_owned()).or_default() = status;
        } else {
            parent.files.insert(
                name.to_owned(),
                Tracked {
                    size: node.size,
                    stamp: node.stamp,
                    recorded: node.recorded,
                    runs: None,
                    status,
                    link: false,
                    let_be: node.kind == NodeKind::Link,
                    left_out: false,
                },
            );
        }
    }
    // 尚未提交的删除向所在目录汇总。
    for (path, node) in &nodes {
        if !node.present && node.differs && path != below {
            let changed = split(path).0;
            note(&mut tree, below, changed, VcsStatus::Modified, &mut itself);
        }
    }
    let mut changed = |row: &Row<'_>| {
        let key = look.fold(row.text(0)?);
        let status = if row.number(1).is_some_and(|conflict| conflict != 0) {
            VcsStatus::Conflicted
        } else if row.bytes(2).is_some() {
            VcsStatus::Modified
        } else {
            return Some(());
        };
        note(&mut tree, below, &key, status, &mut itself);
        Some(())
    };
    database
        .rows(ACTUAL, &words, &mut changed)
        .or_else(|| database.rows(ACTUAL_17, &words, &mut changed))?;
    Some(Known {
        present: nodes.get(below).is_some_and(|node| node.present),
        database,
        folder,
        tree,
        itself,
    })
}

/// 合并状态时优先保留冲突。
fn note(
    tree: &mut Tree,
    below: &str,
    path: &str,
    status: VcsStatus,
    itself: &mut Option<VcsStatus>,
) {
    if path == below {
        *itself = (*itself).max(Some(status));
        return;
    }
    let (parent, name) = split(path);
    let folder = folder_in(tree, below, parent);
    if let Some(file) = folder.files.get_mut(name) {
        file.status = file.status.max(Some(status));
    } else {
        let known = folder.folders.entry(name.to_owned()).or_default();
        *known = (*known).max(Some(status));
    }
}

/// 获取数据库中实际记录的路径拼写。
pub(super) fn spelled(
    look: &Look<'_>,
    database: &Database,
    dir: &Path,
    below: &str,
) -> Option<String> {
    let given = dir.strip_prefix(&look.root).ok()?.to_str()?;
    let given = given.replace('\\', "/");
    let mut found = None;
    database.rows(
        c"SELECT local_relpath FROM nodes WHERE local_relpath = ?1 LIMIT 1",
        &[&given],
        |row| {
            found = row.text(0).map(str::to_owned);
            Some(())
        },
    )?;
    // 大小写不同则逐层查找。
    if found.is_none() && look.folds {
        database.rows(
            c"SELECT DISTINCT local_relpath FROM nodes WHERE kind = 'dir'",
            &[],
            |row| {
                let path = row.text(0)?;
                if look.fold(path) == below {
                    found = Some(path.to_owned());
                }
                Some(())
            },
        )?;
    }
    Some(found.unwrap_or(given))
}

/// 按操作层次合并节点。
fn node(row: &Row<'_>, before: Option<&Node>) -> Option<Node> {
    let changed = row.number(1)? > 0;
    let presence = row.text(2)?;
    let present = matches!(presence, "normal" | "incomplete");
    let existed = before.is_some_and(|before| before.present);
    Some(Node {
        kind: match row.text(3)? {
            "dir" => NodeKind::Folder,
            "symlink" => NodeKind::Link,
            _ => NodeKind::File,
        },
        present,
        incomplete: presence == "incomplete",
        // 覆盖已有节点也算变化。
        differs: changed && (present != existed || before.is_some_and(|before| before.differs)),
        size: row.number(4).and_then(|size| u64::try_from(size).ok()),
        stamp: row
            .number(5)
            .filter(|&micros| micros != 0)
            .map(|micros| Stamp {
                nanos: i128::from(micros) * 1000,
                unit: 1000,
            }),
        recorded: row.text(6).and_then(|sum| {
            let hex = sum.strip_prefix("$sha1$")?;
            Some(Recorded::Plain(
                crate::format::from_hex(hex)?.try_into().ok()?,
            ))
        }),
    })
}

/// 合并当前目录和祖先的忽略属性。
pub(super) fn ignored(look: &Look<'_>, database: &Database, dir: &Path, folder: &str) -> Gitignore {
    let mut builder = GitignoreBuilder::new(dir);
    let _ = builder.case_insensitive(look.folds);
    let mut add = |patterns: &str| {
        for pattern in patterns.split_whitespace() {
            // 转义仅在 Git 中有特殊含义的字符。
            let own = if pattern.starts_with(['#', '!']) {
                "\\"
            } else {
                ""
            };
            let _ = builder.add_line(None, &format!("{own}{pattern}"));
        }
    };
    add(IGNORED);
    let mut at = folder;
    loop {
        let mut properties = None;
        let _ = database.rows(PROPERTIES, &[at], |row| {
            properties = row
                .bytes(1)
                .map(<[u8]>::to_vec)
                .or_else(|| properties.take());
            Some(())
        });
        for (name, value) in pairs(&properties.unwrap_or_default()) {
            if name == "svn:global-ignores" || (name == "svn:ignore" && at == folder) {
                add(&value);
            }
        }
        if at.is_empty() {
            break;
        }
        at = split(at).0;
    }
    builder.build().unwrap_or_else(|_| Gitignore::empty())
}

/// 解析以空格或长度前缀分隔的 SVN 属性。
fn pairs(list: &[u8]) -> Vec<(String, String)> {
    fn item<'l>(rest: &mut &'l [u8]) -> Option<&'l [u8]> {
        *rest = rest.trim_ascii_start();
        let first = *rest.first()?;
        let end = rest
            .iter()
            .position(|&b| b.is_ascii_whitespace() || b == b')')
            .unwrap_or(rest.len());
        let word = &rest[..end];
        if first.is_ascii_digit() {
            let len: usize = std::str::from_utf8(word).ok()?.parse().ok()?;
            let start = end + 1;
            let value = rest.get(start..start.checked_add(len)?)?;
            *rest = &rest[start + len..];
            return Some(value);
        }
        *rest = &rest[end..];
        (!word.is_empty()).then_some(word)
    }
    let mut found = Vec::new();
    let Some(mut rest) = list.trim_ascii().strip_prefix(b"(") else {
        return found;
    };
    while let Some(name) = item(&mut rest) {
        let Some(value) = item(&mut rest) else { break };
        found.push((
            String::from_utf8_lossy(name).into_owned(),
            String::from_utf8_lossy(value).into_owned(),
        ));
    }
    found
}
