//! 只在后台读取本地工作副本。命令失败或输出不完整时放弃该仓库的角标，避免误报为干净。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use arke_core::entry::{Entry, EntryKind};

/// 顺序即目录汇总优先级，冲突不能被后读到的普通修改覆盖。
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(in crate::explorer) enum Status {
    Clean,
    Changed,
    Conflict,
}

/// 键为相对当前浏览目录的路径，兼容详细信息视图中展开的多层行。
pub(super) type Badges = HashMap<PathBuf, Status>;

/// Git 工作树的标记也可以是指向实际管理目录的文件。
#[derive(Clone, Copy)]
enum Kind {
    Git,
    Svn,
}

/// 上级只需仓库根状态，普通浏览只需一层，展开树或搜索才需要逐条保留深层路径。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Root,
    Children,
    Tree,
}

fn root_at(dir: &Path) -> Option<Kind> {
    if dir.join(".git").exists() {
        Some(Kind::Git)
    } else if dir.join(".svn/wc.db").is_file() {
        Some(Kind::Svn)
    } else {
        None
    }
}

/// 进入管理目录后不再向上查找仓库，避免把版本库内部文件当成工作副本。
fn administrative(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name == ".git" || name == ".svn")
}

/// 仓库外也检查直属子文件夹，以便在上一级看到工作副本根目录的汇总。
/// 切走或关闭开关时接收端被释放，后续子目录无需再启动命令。
pub(super) fn scan(
    dir: &Path,
    entries: &[Entry],
    nested: bool,
    cancelled: impl Fn() -> bool,
) -> (Badges, bool) {
    if dir.ancestors().any(administrative) {
        return (Badges::new(), false);
    }
    let owner = dir
        .ancestors()
        .find_map(|root| root_at(root).map(|kind| (root, kind)));
    let mut badges = Badges::new();
    let mut watching = owner.is_some();
    if let Some((root, kind)) = owner {
        badges = read(
            kind,
            dir,
            root,
            if nested { Scope::Tree } else { Scope::Children },
        )
        .unwrap_or_default();
    }
    for entry in entries {
        if cancelled() {
            break;
        }
        let name = Path::new(&*entry.name);
        if entry.kind != EntryKind::Dir || entry.is_cloud_placeholder() || administrative(name) {
            continue;
        }
        let child = dir.join(name);
        if let Some(kind) = root_at(&child) {
            watching = true;
            // 展开上一级中的仓库根时，子项也需要以浏览目录为基准的完整键。
            let scope = if nested { Scope::Tree } else { Scope::Root };
            let outer = badges.remove(name);
            if let Some(states) = read(kind, &child, &child, scope) {
                for (path, status) in states {
                    if path.as_os_str().is_empty() {
                        // 外层仓库的冲突优先于内层状态。
                        badges.insert(
                            name.to_owned(),
                            if outer == Some(Status::Conflict) {
                                Status::Conflict
                            } else {
                                status
                            },
                        );
                    } else {
                        badges.insert(name.join(path), status);
                    }
                }
            }
        }
    }
    (badges, watching)
}

/// 仅从绝对的 PATH 目录选择程序，不在浏览的仓库里查找同名可执行文件。
fn command(name: &str, dir: &Path) -> Option<Command> {
    let program = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let exe = std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|p| p.is_absolute())
        .map(|p| p.join(&program))
        .find(|p| p.is_file())?;
    let mut cmd = Command::new(exe);
    cmd.current_dir(dir)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    crate::platform::sys::without_console(&mut cmd);
    Some(cmd)
}

/// 客户端可能在失败前输出部分记录，必须先确认退出码。
fn output(cmd: &mut Command) -> Option<Vec<u8>> {
    let result = cmd.output().ok()?;
    result.status.success().then_some(result.stdout)
}

/// 只读本地状态，不联系远端。仅需根目录汇总时跳过逐个列出干净文件。
fn read(kind: Kind, dir: &Path, root: &Path, scope: Scope) -> Option<Badges> {
    match kind {
        Kind::Git => {
            let mut git = command("git", dir)?;
            git.env("GIT_NO_LAZY_FETCH", "1")
                .env("GIT_TERMINAL_PROMPT", "0")
                .args(["--no-optional-locks", "-c", "core.fsmonitor=false"]);
            // 浏览不应运行仓库配置的外部转换程序。保留过滤器名称，覆盖其执行入口。
            let keys =
                output(command("git", dir)?.args(["config", "--null", "--name-only", "--list"]))?;
            for key in std::str::from_utf8(&keys).ok()?.split('\0') {
                if key.starts_with("filter.")
                    && (key.ends_with(".clean")
                        || key.ends_with(".process")
                        || key.ends_with(".required"))
                {
                    let value = if key.ends_with(".required") {
                        "false"
                    } else {
                        ""
                    };
                    git.arg("-c").arg(format!("{key}={value}"));
                }
            }
            // 禁用重命名折叠，使跨目录移动的两端都能向上汇总。
            let changed = output(git.args([
                "status",
                "--porcelain=v1",
                "-z",
                "--no-renames",
                if scope == Scope::Tree {
                    "--untracked-files=all"
                } else {
                    "--untracked-files=normal"
                },
                "--ignore-submodules=all",
                "--",
                ".",
            ]))?;
            let tracked = if scope != Scope::Root {
                output(command("git", dir)?.args([
                    "--no-optional-locks",
                    "-c",
                    "core.fsmonitor=false",
                    "ls-files",
                    "--cached",
                    "-z",
                    "--",
                    ".",
                ]))?
            } else {
                Vec::new()
            };
            git_badges(&tracked, &changed, dir.strip_prefix(root).ok()?, scope)
        }
        Kind::Svn => {
            let mut svn = command("svn", dir)?;
            svn.args(["status", "--xml", "--non-interactive", "--ignore-externals"]);
            if scope != Scope::Root {
                svn.arg("--verbose");
            }
            svn_badges(&output(svn.arg("."))?, scope)
        }
    }
}

/// 空路径保存整个工作副本的状态。删除的文件虽已不在列表中，仍要计入父目录。
fn mark(badges: &mut Badges, path: &Path, status: Status, scope: Scope) {
    let path = match scope {
        Scope::Root => Path::new(""),
        Scope::Children => path.iter().next().map_or(Path::new(""), Path::new),
        Scope::Tree => path,
    };
    for item in path.ancestors() {
        if let Some(old) = badges.get_mut(item) {
            if *old >= status {
                break;
            }
            *old = status;
        } else {
            badges.insert(item.to_owned(), status);
        }
    }
}

/// `ls-files` 相对命令所在目录，porcelain v1 始终相对仓库根。NUL 分隔可保留空格和换行。
fn git_badges(tracked: &[u8], changed: &[u8], prefix: &Path, scope: Scope) -> Option<Badges> {
    let mut badges = Badges::from([(PathBuf::new(), Status::Clean)]);
    for name in tracked.split(|&c| c == 0).filter(|n| !n.is_empty()) {
        mark(
            &mut badges,
            Path::new(std::str::from_utf8(name).ok()?),
            Status::Clean,
            scope,
        );
    }
    for row in changed.split(|&c| c == 0).filter(|r| !r.is_empty()) {
        let [x, y, b' ', name @ ..] = row else {
            return None;
        };
        let status = match [*x, *y] {
            [b'!', b'!'] => continue,
            [b'U', _] | [_, b'U'] | [b'A', b'A'] | [b'D', b'D'] => Status::Conflict,
            _ => Status::Changed,
        };
        let path = Path::new(std::str::from_utf8(name).ok()?)
            .strip_prefix(prefix)
            .ok()?;
        mark(&mut badges, path, status, scope);
    }
    Some(badges)
}

/// SVN 的内容、属性和树冲突独立报告，XML 解析同时还原文件名中的转义字符。
fn svn_badges(xml: &[u8], scope: Scope) -> Option<Badges> {
    let doc = roxmltree::Document::parse(std::str::from_utf8(xml).ok()?).ok()?;
    if !doc.root_element().has_tag_name("status") {
        return None;
    }
    let mut badges = Badges::from([(PathBuf::new(), Status::Clean)]);
    for node in doc.descendants().filter(|n| n.has_tag_name("wc-status")) {
        let name = node.parent()?.attribute("path")?;
        let item = node.attribute("item")?;
        let props = node.attribute("props");
        let status = if item == "conflicted"
            || props == Some("conflicted")
            || node.attribute("tree-conflicted") == Some("true")
        {
            Status::Conflict
        } else if matches!(item, "ignored" | "external") {
            continue;
        } else if item == "normal" && props != Some("modified") {
            Status::Clean
        } else {
            Status::Changed
        };
        let path = Path::new(name);
        mark(
            &mut badges,
            path.strip_prefix(".").unwrap_or(path),
            status,
            scope,
        );
    }
    Some(badges)
}

#[cfg(test)]
mod tests;
