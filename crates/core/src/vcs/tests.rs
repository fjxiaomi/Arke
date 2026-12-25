// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! 使用临时 Git 仓库、模拟文件系统及 SVN 数据库验证状态读取。

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

use super::sqlite::Database;
use super::*;
use crate::fake::FakeFs;
use crate::fs::RealFs;

fn scan(
    fs: &dyn Fs,
    dir: &Path,
    entries: &[Entry],
    compared: &mut Compared,
) -> Result<VcsScan, Unread> {
    let mut each = HashMap::new();
    let scan =
        Scanner::new(fs, compared, &|| false).scan(dir, entries, &|_| Seen::New, &mut |told| {
            if let Told::Is(name, status) = told {
                each.insert(Arc::clone(name), status);
            }
        })?;
    assert_eq!(each, scan.items, "told one by one, and all in the end");
    Ok(scan)
}

fn all_marks(dir: &Path) -> BTreeMap<String, VcsStatus> {
    let entries: Vec<Entry> = RealFs.read_dir(dir).unwrap().flatten().collect();
    by_name(scan(&RealFs, dir, &entries, &mut Compared::default()).unwrap())
}

fn marks(dir: &Path) -> BTreeMap<String, VcsStatus> {
    marks_with(dir, &mut Compared::default())
}

fn marks_with(dir: &Path, compared: &mut Compared) -> BTreeMap<String, VcsStatus> {
    let entries: Vec<Entry> = RealFs.read_dir(dir).unwrap().flatten().collect();
    let mut marks = by_name(scan(&RealFs, dir, &entries, compared).unwrap());
    marks.retain(|_, status| *status != VcsStatus::Unchanged);
    marks
}

fn mark_of(dir: &Path) -> Option<VcsStatus> {
    let entries = [RealFs.stat(dir).unwrap()];
    let around = dir.parent().unwrap();
    let scan = scan(&RealFs, around, &entries, &mut Compared::default());
    scan.unwrap().items.into_values().next()
}

fn unchanged(dir: &Path) -> Vec<String> {
    let marks = all_marks(dir).into_iter();
    marks
        .filter(|(_, status)| *status == VcsStatus::Unchanged)
        .map(|(name, _)| name)
        .collect()
}

fn by_name(scan: VcsScan) -> BTreeMap<String, VcsStatus> {
    scan.items
        .into_iter()
        .map(|(name, status)| (name.to_string(), status))
        .collect()
}

fn told<'a>(items: impl IntoIterator<Item = (&'a str, VcsStatus)>) -> BTreeMap<String, VcsStatus> {
    items
        .into_iter()
        .map(|(name, status)| (name.to_owned(), status))
        .collect()
}

/// 隔离用户配置，使用临时仓库生成测试记录。
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=A Tester",
            "-c",
            "user.email=tester@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "protocol.file.allow=always",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-file"))
        .output()
        .expect("git is installed where the tests run");
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    // 冲突合并预期会返回非零状态。
    assert!(
        output.status.success() || args[0] == "merge",
        "git {args:?}: {text}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    text
}

fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn age(dir: &Path, name: &str, seconds: u64) {
    std::fs::File::options()
        .write(true)
        .open(dir.join(name))
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(seconds))
        .unwrap();
}

/// 建立包含多层目录及忽略规则的工作副本。
fn repository(options: &[&str]) -> tempfile::TempDir {
    let made = tempfile::tempdir().unwrap();
    let dir = made.path();
    git(dir, &[&["init", "-q", "-b", "main"], options].concat());
    for (name, text) in [
        ("kept.txt", "kept\n"),
        ("other.txt", "other\n"),
        ("src/main.rs", "fn main() {}\n"),
        ("src/deep/er/one.txt", "one\n"),
        ("docs/a.md", "# a\n"),
        (".gitignore", "*.log\n/target/\n!keep.log\n"),
    ] {
        write(dir, name, text);
        age(dir, name, 100);
    }
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "初始化测试仓库"]);
    made
}

#[test]
fn unchanged_items_are_told_from_ignored_ones() {
    let made = repository(&[]);
    let dir = made.path();
    write(dir, "some.log", "ignored\n");
    write(dir, "target/out.txt", "ignored\n");
    write(dir, "docs/new.md", "new\n");
    let all = [".gitignore", "docs", "kept.txt", "other.txt", "src"];
    assert_eq!(unchanged(dir), all);
    assert_eq!(marks(dir), told([]));
    assert_eq!(unchanged(&dir.join("src")), ["deep", "main.rs"]);
    let git = dir.join(".git");
    let outside = tempfile::tempdir().unwrap();
    for dir in [git.as_path(), outside.path()] {
        let no = scan(&RealFs, dir, &[], &mut Compared::default()).unwrap();
        assert!(no.records.is_none() && no.items.is_empty());
    }
}

struct Unreadable(PathBuf);

impl Fs for Unreadable {
    fn read_dir(&self, path: &Path) -> std::io::Result<crate::fs::DirIter> {
        if path == self.0 {
            return Err(ErrorKind::PermissionDenied.into());
        }
        RealFs.read_dir(path)
    }
    fn stat(&self, path: &Path) -> std::io::Result<Entry> {
        RealFs.stat(path)
    }
    fn watch(
        &self,
        path: &Path,
        on_event: crate::fs::WatchCallback,
    ) -> std::io::Result<Box<dyn Send>> {
        RealFs.watch(path, on_event)
    }
    fn read(&self, path: &Path, max_len: u64) -> std::io::Result<Vec<u8>> {
        if path.ends_with("a.md") {
            return Err(ErrorKind::PermissionDenied.into());
        }
        RealFs.read(path, max_len)
    }
    fn read_head(&self, path: &Path, len: u64) -> std::io::Result<Vec<u8>> {
        RealFs.read_head(path, len)
    }
}

/// 无法确认的文件不能误标为未变化。
#[test]
fn what_isnt_known_is_not_told_to_be_unchanged() {
    let made = repository(&[]);
    let dir = made.path();
    age(dir, "docs/a.md", 50);

    let look = |hidden: &str, at: &Path| {
        let entries: Vec<Entry> = RealFs.read_dir(at).unwrap().flatten().collect();
        let fs = Unreadable(dir.join(hidden));
        by_name(scan(&fs, at, &entries, &mut Compared::default()).unwrap())
    };
    let top = look("nothing", dir);
    assert_eq!(top.get("docs"), None);
    assert_eq!(top.get("src"), Some(&VcsStatus::Unchanged));
    assert_eq!(look("nothing", &dir.join("docs")).get("a.md"), None);
    assert_eq!(look("src/deep/er", dir).get("src"), None);
    assert_eq!(look("src/deep/er", &dir.join("src")).get("deep"), None);

    git(dir, &["update-index", "--assume-unchanged", "kept.txt"]);
    git(dir, &["update-index", "--skip-worktree", "src/main.rs"]);
    assert_eq!(unchanged(dir), [".gitignore", "docs", "other.txt"]);
    assert_eq!(unchanged(&dir.join("src")), ["deep"]);
    std::fs::remove_file(dir.join("src/main.rs")).unwrap();
    assert_eq!(unchanged(dir), [".gitignore", "docs", "other.txt", "src"]);

    let head = std::fs::read(dir.join(".git/HEAD")).unwrap();
    write(dir, ".git/HEAD", &"5".repeat(40));
    assert_eq!(all_marks(dir), told([]));
    write(dir, "other.txt", "changed\n");
    assert_eq!(all_marks(dir), told([("other.txt", VcsStatus::Modified)]));
    std::fs::write(dir.join(".git/HEAD"), head).unwrap();
    assert_eq!(unchanged(dir), [".gitignore", "docs", "src"]);
}

#[test]
fn a_link_is_told_to_be_unchanged() {
    let made = repository(&[]);
    let dir = made.path();
    write(dir, "docs/link", "a.md");
    age(dir, "docs/link", 100);
    git(dir, &["config", "core.symlinks", "false"]);
    let id = git(dir, &["hash-object", "-w", "docs/link"]);
    let info = format!("120000,{},docs/link", id.trim());
    git(dir, &["update-index", "--add", "--cacheinfo", &info]);
    git(dir, &["commit", "-q", "-m", "添加符号链接"]);
    assert_eq!(unchanged(&dir.join("docs")), ["a.md", "link"]);
    assert_eq!(unchanged(dir).len(), 5);
    write(dir, "docs/link", "b.md");
    age(dir, "docs/link", 50);
    assert_eq!(
        marks(&dir.join("docs")),
        told([("link", VcsStatus::Modified)])
    );
}

#[test]
fn changes_are_told_and_folders_tell_what_is_in_them() {
    use VcsStatus::{Added, Modified, Untracked};
    for options in [&[][..], &["--object-format=sha256"], &["--template="]] {
        let made = repository(options);
        let dir = made.path();
        write(dir, "kept.txt", "changed\n");
        write(dir, "src/deep/er/one.txt", "two\n");
        write(dir, "new.txt", "new\n");
        write(dir, "added.txt", "added\n");
        write(dir, "fresh/in.txt", "in\n");
        write(dir, "loose/in.txt", "in\n");
        write(dir, "logs/only.log", "ignored\n");
        write(dir, "some.log", "ignored\n");
        write(dir, "keep.log", "not ignored\n");
        write(dir, "target/out.txt", "ignored\n");
        std::fs::create_dir(dir.join("empty")).unwrap();
        git(dir, &["add", "added.txt", "fresh"]);
        assert_eq!(
            marks(dir),
            told([
                ("kept.txt", Modified),
                ("src", Modified),
                ("new.txt", Untracked),
                ("added.txt", Added),
                ("fresh", Added),
                ("loose", Untracked),
                ("keep.log", Untracked),
            ]),
            "{options:?}"
        );
        assert_eq!(marks(&dir.join("src")), told([("deep", Modified)]));
        assert_eq!(marks(&dir.join("target")), told([]));
        assert_eq!(marks(&dir.join("fresh")), told([("in.txt", Added)]));
        assert_eq!(marks(&dir.join("loose")), told([("in.txt", Untracked)]));
    }
}

#[test]
fn staged_changes_are_told() {
    use VcsStatus::Modified;
    let made = repository(&[]);
    let dir = made.path();
    for number in 0..40 {
        write(dir, &format!("many/{number}.txt"), &"line\n".repeat(number));
    }
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "添加测试文件"]);
    write(dir, "many/7.txt", "else\n");
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "更新测试文件"]);
    for packed in [false, true] {
        if packed {
            git(dir, &["reset", "-q", "--hard"]);
            git(dir, &["gc", "-q", "--aggressive", "--prune=now"]);
            assert_eq!(marks(dir), told([]));
        }
        write(dir, "many/7.txt", "staged\n");
        write(dir, "docs/a.md", "# staged\n");
        git(dir, &["add", "."]);
        git(dir, &["rm", "-q", "--cached", "src/deep/er/one.txt"]);
        std::fs::remove_file(dir.join("src/deep/er/one.txt")).unwrap();
        assert_eq!(
            marks(dir),
            told([("many", Modified), ("docs", Modified), ("src", Modified)]),
            "packed: {packed}"
        );
        assert_eq!(marks(&dir.join("many")), told([("7.txt", Modified)]));
    }
}

/// 覆盖旧版索引和第四版路径压缩格式。
#[test]
fn every_index_version_is_read() {
    let made = repository(&[]);
    let dir = made.path();
    write(dir, "src/named.txt", "");
    for version in ["2", "3", "4"] {
        git(
            dir,
            &["update-index", "--index-version", version, "--force-write"],
        );
        git(dir, &["add", "-N", "src/named.txt"]);
        write(dir, "docs/a.md", "# changed\n");
        assert_eq!(
            marks(&dir.join("src")),
            told([("named.txt", VcsStatus::Added)]),
            "version {version}"
        );
        assert_eq!(
            marks(&dir.join("docs")),
            told([("a.md", VcsStatus::Modified)])
        );
    }
}

#[test]
fn a_file_with_another_date_is_compared() {
    let made = repository(&[]);
    let dir = made.path();
    age(dir, "kept.txt", 50);
    let mut compared = Compared::default();
    assert_eq!(marks_with(dir, &mut compared), told([]));
    assert_eq!(compared.answers.len(), 1);
    write(dir, "kept.txt", "tpek\n");
    age(dir, "kept.txt", 40);
    let changed = told([("kept.txt", VcsStatus::Modified)]);
    assert_eq!(marks_with(dir, &mut compared), changed);

    git(dir, &["config", "core.autocrlf", "true"]);
    let long = format!("{}\r\nend\r\n", "x".repeat(256 * 1024 - 1));
    let files = [
        ("crlf.txt", "a\r\nb\r\n"),
        ("mixed.txt", "a\r\nb\r\r\n\r"),
        ("long.txt", &long),
    ];
    for (name, text) in files {
        write(dir, name, text);
    }
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "测试换行符"]);
    for (name, _) in files {
        age(dir, name, 30);
    }
    assert_eq!(marks(dir), told([]));
}

/// 比较 Git LFS 指针与工作树中下载的文件。
#[test]
fn a_file_kept_with_lfs_is_unchanged() {
    let made = repository(&[]);
    let dir = made.path();
    let content = "a large picture\n";
    let pointer = git::lfs_pointer(&Sha256::digest(content), content.len() as u64);
    write(dir, "large.png", content);
    let mut compared = Compared::default();
    let look = Look {
        fs: &RealFs,
        root: dir.to_path_buf(),
        folds: false,
        compared: &mut compared,
        stale: &|| false,
        sure: true,
    };
    let like = git::Oid::from_bytes(&[0; 20]).unwrap();
    let kept = Recorded::Blob(git::Oid::of_blob(like, pointer.as_bytes()));
    let path = dir.join("large.png");
    let same = |size: usize| look.same_content(&path, size as u64, kept);
    assert_eq!(same(content.len()), Some(true));
    assert_eq!(same(content.len() + 1), Some(false));
}

#[test]
fn conflicts_and_left_out_files() {
    use VcsStatus::{Conflicted, Modified};
    let made = repository(&[]);
    let dir = made.path();
    git(dir, &["checkout", "-q", "-b", "side"]);
    write(dir, "src/main.rs", "fn side() {}\n");
    git(dir, &["commit", "-q", "-am", "提交侧分支修改"]);
    git(dir, &["checkout", "-q", "main"]);
    write(dir, "src/main.rs", "fn other() {}\n");
    git(dir, &["commit", "-q", "-am", "修改主分支文件"]);
    git(dir, &["merge", "-q", "side"]);
    assert_eq!(marks(dir), told([("src", Conflicted)]));
    assert_eq!(marks(&dir.join("src")), told([("main.rs", Conflicted)]));
    git(dir, &["reset", "-q", "--hard"]);

    write(dir, "kept.txt", "mine\n");
    git(dir, &["update-index", "--assume-unchanged", "kept.txt"]);
    git(dir, &["update-index", "--skip-worktree", "docs/a.md"]);
    std::fs::remove_dir_all(dir.join("docs")).unwrap();
    assert_eq!(marks(dir), told([]));
    std::fs::remove_dir_all(dir.join("src/deep")).unwrap();
    assert_eq!(marks(dir), told([("src", Modified)]));
}

#[test]
fn linked_working_copies_and_submodules() {
    let made = repository(&[]);
    let dir = made.path();
    let more = tempfile::tempdir().unwrap();
    let linked = more.path().join("linked");
    git(
        dir,
        &["worktree", "add", "-q", linked.to_str().unwrap(), "-b", "w"],
    );
    write(&linked, "kept.txt", "changed\n");
    git(&linked, &["add", "kept.txt"]);
    write(&linked, "docs/a.md", "# changed\n");
    assert_eq!(
        marks(&linked),
        told([
            ("kept.txt", VcsStatus::Modified),
            ("docs", VcsStatus::Modified)
        ])
    );
    assert_eq!(marks(dir), told([]));

    let inner = repository(&[]);
    git(
        dir,
        &[
            "submodule",
            "--quiet",
            "add",
            inner.path().to_str().unwrap(),
            "inner",
        ],
    );
    git(dir, &["commit", "-q", "-m", "添加嵌套仓库"]);
    git(dir, &["init", "-q", "nested"]);
    assert_eq!(marks(dir), told([]));
    write(&dir.join("inner"), "docs/a.md", "# changed\n");
    assert_eq!(
        marks(&dir.join("inner")),
        told([("docs", VcsStatus::Modified)])
    );
}

#[test]
fn submodules_tell_what_is_in_them() {
    use VcsStatus::{Added, Modified, Unchanged};
    let innermost = repository(&[]);
    let inner = repository(&[]);
    let add = |to: &Path, from: &Path, at: &str| {
        git(
            to,
            &["submodule", "--quiet", "add", from.to_str().unwrap(), at],
        );
    };
    add(inner.path(), innermost.path(), "more/deepest");
    git(inner.path(), &["commit", "-q", "-m", "初始化内层仓库"]);
    let made = repository(&[]);
    let dir = made.path();
    add(dir, inner.path(), "libs/inner");
    let inside = dir.join("libs/inner");
    git(
        &inside,
        &["submodule", "--quiet", "update", "--init", "--recursive"],
    );
    let libs = || all_marks(&dir.join("libs"));
    assert_eq!(libs(), told([("inner", Added)]));
    assert_eq!(all_marks(dir).get("libs"), Some(&Added));
    git(dir, &["commit", "-q", "-m", "添加嵌套仓库"]);

    let is = |status: VcsStatus, why: &str| {
        assert_eq!(libs(), told([("inner", status)]), "{why}");
        assert_eq!(all_marks(dir).get("libs"), Some(&status), "{why}");
    };
    is(Unchanged, "as it was added");
    write(&inside, "new.txt", "new\n");
    is(Unchanged, "a new file");
    let deepest = inside.join("more/deepest");
    write(&deepest, "docs/a.md", "# changed\n");
    is(Modified, "a changed file two repositories down");
    git(&deepest, &["checkout", "-q", "."]);
    is(Unchanged, "changed back");
    write(&inside, "kept.txt", "changed\n");
    git(&inside, &["add", "kept.txt"]);
    is(Modified, "added");
    git(&inside, &["commit", "-q", "-m", "修改子模块文件"]);
    is(Modified, "committed in it");
    git(dir, &["add", "libs/inner"]);
    is(Modified, "added outside");
    git(dir, &["commit", "-q", "-m", "更新测试提交"]);
    is(Unchanged, "committed outside");

    git(
        dir,
        &["submodule", "--quiet", "deinit", "--force", "libs/inner"],
    );
    assert_eq!(libs(), told([]));
    write(dir, "libs/readme.txt", "read\n");
    git(dir, &["add", "libs/readme.txt"]);
    git(dir, &["commit", "-q", "-m", "更新说明"]);
    assert_eq!(all_marks(dir).get("libs"), Some(&Unchanged));
    std::fs::remove_dir(dir.join("libs/inner")).unwrap();
    assert_eq!(all_marks(dir).get("libs"), Some(&Modified), "taken away");
}

#[test]
fn working_copies_are_told_from_the_folder_they_are_in() {
    use VcsStatus::{Conflicted, Modified, Unchanged, Untracked};
    let made = tempfile::tempdir().unwrap();
    let outer = made.path();
    let project = |name: &str| {
        let dir = outer.join(name);
        std::fs::create_dir(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        write(&dir, "kept.txt", "kept\n");
        write(&dir, "src/a.txt", "a\n");
        age(&dir, "kept.txt", 100);
        age(&dir, "src/a.txt", 100);
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "初始化测试仓库"]);
        dir
    };
    let clean = project("clean");
    write(&clean, "new.txt", "not under version control\n");
    write(&project("changed"), "src/a.txt", "changed\n");
    std::fs::remove_file(project("deleted").join("src/a.txt")).unwrap();
    let staged = project("staged");
    write(&staged, "more.txt", "more\n");
    git(&staged, &["add", "."]);
    let clash = project("clash");
    git(&clash, &["checkout", "-q", "-b", "side"]);
    write(&clash, "kept.txt", "side\n");
    git(&clash, &["commit", "-q", "-am", "提交侧分支修改"]);
    git(&clash, &["checkout", "-q", "main"]);
    write(&clash, "kept.txt", "main\n");
    git(&clash, &["commit", "-q", "-am", "提交主分支修改"]);
    git(&clash, &["merge", "-q", "side"]);
    git(&clean, &["worktree", "add", "-q", "../linked"]);
    let bare = outer.join("bare");
    std::fs::create_dir(&bare).unwrap();
    git(
        &bare,
        &["clone", "-q", "--bare", clean.to_str().unwrap(), ".git"],
    );
    git(&bare, &["worktree", "add", "-q", "main"]);
    std::fs::create_dir(outer.join("empty")).unwrap();
    git(&outer.join("empty"), &["init", "-q"]);
    write(outer, "plain/a.txt", "a\n");
    write(outer, "loose.txt", "loose\n");
    let projects = told([
        ("clean", Unchanged),
        ("changed", Modified),
        ("deleted", Modified),
        ("staged", Modified),
        ("clash", Conflicted),
        ("linked", Unchanged),
    ]);
    assert_eq!(all_marks(outer), projects);
    assert_eq!(all_marks(&bare), told([("main", Unchanged)]));

    let around = repository(&[]);
    let dir = around.path();
    write(dir, "loose/in.txt", "in\n");
    git(dir, &["clone", "-q", clean.to_str().unwrap(), "nested"]);
    git(dir, &["clone", "-q", clean.to_str().unwrap(), "target"]);
    write(&dir.join("target"), "kept.txt", "changed\n");
    let marks = all_marks(dir);
    assert_eq!(marks.get("nested"), Some(&Unchanged));
    assert_eq!(marks.get("target"), Some(&Modified));
    assert_eq!(marks.get("loose"), Some(&Untracked));
    assert_eq!(mark_of(dir), Some(Unchanged), "they aren't its own");
}

/// 已知目录应直接复用结果，在读取子仓库前先报告它们。
#[test]
fn only_new_folders_are_looked_into() {
    let fs = FakeFs::new();
    let outer = PathBuf::from(if cfg!(windows) { r"C:\all" } else { "/all" });
    for name in ["new", "same", "plain", "none"] {
        let records = outer.join(name).join(".git");
        let index = vec![listed("index", EntryKind::File)];
        if name != "none" {
            fs.insert_dir(&records, index);
            fs.set_content(records.join("index"), index_of(&["a.txt"]));
        }
        fs.insert_dir(outer.join(name), vec![listed("a.txt", EntryKind::File)]);
    }
    let link = EntryKind::Link { is_dir: true };
    let mut entries = ["new", "same", "plain", "none"].map(|name| listed(name, EntryKind::Dir));
    entries[3] = listed("none", link);
    let seen = |entry: &Entry| match &*entry.name {
        "same" => Seen::Same,
        "plain" => Seen::Plain,
        _ => Seen::New,
    };
    let mut own = Vec::new();
    let mut compared = Compared::default();
    let scan = Scanner::new(&*fs, &mut compared, &|| false)
        .scan(&outer, &entries, &seen, &mut |told| {
            if let Told::Own(names) = told {
                assert!(fs.read_paths().is_empty(), "nothing is read yet");
                own = names.to_vec();
            }
        })
        .unwrap();
    let names = |list: &[Arc<str>]| list.iter().map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!(names(&own), ["new", "same"]);
    assert_eq!(names(&scan.own), ["new", "same"]);
    assert_eq!(names(&scan.same), ["same"]);
    let looked = |name: &str| {
        let dir = outer.join(name);
        fs.statted()
            .iter()
            .any(|path| path.starts_with(&dir) && *path != dir)
    };
    assert!(looked("new") && !looked("same") && !looked("plain") && !looked("none"));

    fs.clear_content(outer.join("new").join(".git").join("index"));
    let scan = scan_with(&fs, &outer, &entries, &seen);
    assert_eq!(names(&scan.unread), ["new"]);
}

fn scan_with(
    fs: &Arc<FakeFs>,
    dir: &Path,
    entries: &[Entry],
    seen: &dyn Fn(&Entry) -> Seen,
) -> VcsScan {
    Scanner::new(&**fs, &mut Compared::default(), &|| false)
        .scan(dir, entries, seen, &mut |_| {})
        .unwrap()
}

#[test]
fn nothing_is_fetched_from_the_cloud() {
    const RECALL_ON_OPEN: u32 = 0x4_0000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    let outer = PathBuf::from(if cfg!(windows) { r"C:\all" } else { "/all" });
    let made = |name: &str, folder: u32, index: u32| {
        let fs = FakeFs::new();
        let records = outer.join(name).join(".git");
        fs.insert_dir(
            &records,
            vec![Entry::new("index", EntryKind::File, 1, None, index)],
        );
        fs.set_content(records.join("index"), index_of(&["a.txt"]));
        let entries = [Entry::new(name, EntryKind::Dir, 0, None, folder)];
        let scan = scan_with(&fs, &outer, &entries, &|_| Seen::New);
        assert!(scan.items.is_empty() && scan.unread.is_empty());
        fs
    };
    let looked = made("folder", RECALL_ON_OPEN, 0).statted();
    let inside = outer.join("folder");
    assert!(!looked.iter().any(|path| path.starts_with(&inside)));
    let read = made("index", 0, RECALL_ON_DATA_ACCESS).read_paths();
    assert!(!read.iter().any(|path| path.ends_with("index")), "{read:?}");
}

#[test]
fn a_repository_without_a_commit() {
    let made = tempfile::tempdir().unwrap();
    let dir = made.path();
    git(dir, &["init", "-q"]);
    write(dir, "a.txt", "a\n");
    write(dir, "b.txt", "b\n");
    let untracked = VcsStatus::Untracked;
    assert_eq!(
        marks(dir),
        told([("a.txt", untracked), ("b.txt", untracked)])
    );
    git(dir, &["add", "a.txt"]);
    assert_eq!(
        marks(dir),
        told([("a.txt", VcsStatus::Added), ("b.txt", untracked)])
    );
}

#[test]
fn a_broken_index_is_no_working_copy() {
    let made = repository(&[]);
    let dir = made.path();
    let index = dir.join(".git/index");
    let bytes = std::fs::read(&index).unwrap();
    let fs = FakeFs::new();
    let entries = copy_into(&fs, dir);
    for len in 0..bytes.len() {
        fs.set_content(&index, bytes[..len].to_vec());
        let _ = scan(&*fs, dir, &entries, &mut Compared::default());
    }
    for at in 0..bytes.len() {
        let mut broken = bytes.clone();
        broken[at] ^= 0xff;
        fs.set_content(&index, broken);
        let _ = scan(&*fs, dir, &entries, &mut Compared::default());
    }
}

/// 将真实目录复制到可控制读取结果的模拟文件系统。
fn copy_into(fs: &FakeFs, dir: &Path) -> Vec<Entry> {
    let entries: Vec<Entry> = RealFs.read_dir(dir).unwrap().flatten().collect();
    for entry in &entries {
        let path = dir.join(&*entry.name);
        if entry.kind == EntryKind::Dir {
            copy_into(fs, &path);
        } else {
            fs.set_content(&path, std::fs::read(&path).unwrap());
        }
    }
    fs.insert_dir(dir, entries.clone());
    entries
}

fn top() -> PathBuf {
    PathBuf::from(if cfg!(windows) { r"C:\repo" } else { "/repo" })
}

fn listed(name: &str, kind: EntryKind) -> Entry {
    Entry::new(name, kind, 1, None, 0)
}

/// 构造最小测试索引。
fn index_of(files: &[&str]) -> Vec<u8> {
    let mut bytes = b"DIRC".to_vec();
    bytes.extend(2_u32.to_be_bytes());
    bytes.extend(u32::try_from(files.len()).unwrap().to_be_bytes());
    for name in files {
        let mut entry = vec![0; 24];
        entry.extend(0o100_644_u32.to_be_bytes());
        entry.extend([0; 12]);
        entry.extend([7; 20]);
        entry.extend(u16::try_from(name.len()).unwrap().to_be_bytes());
        entry.extend(name.as_bytes());
        entry.resize((entry.len() + 8) & !7, 0);
        bytes.extend(entry);
    }
    bytes.extend([0; 20]);
    bytes
}

fn made_up(files: &[&str]) -> Arc<FakeFs> {
    let fs = FakeFs::new();
    let records = top().join(".git");
    fs.insert_dir(
        &records,
        vec![
            listed("HEAD", EntryKind::File),
            listed("index", EntryKind::File),
        ],
    );
    fs.set_content(records.join("HEAD"), b"ref: refs/heads/main\n".to_vec());
    fs.set_content(records.join("index"), index_of(files));
    fs
}

#[cfg(windows)]
#[test]
fn records_dont_lead_to_another_server() {
    let here = Path::new(r"C:\repo");
    let share = Path::new(r"\\server\share\repo");
    let elsewhere = [
        "//other/share/x",
        r"\\other\share\x",
        r"\/other\share/x",
        r"/\other/share\x",
        r"\\?\UNC\other\share\x",
        "//?/UNC/other/share/x",
        r"\\.\UNC\other\share\x",
        "//./UNC/other/share/x",
        r"\\?\GLOBALROOT\Device\Mup\other\share\x",
        r"\\other@SSL\share\x",
        r"\\server\more\x",
        r"\\.\UNC\server\share\x",
    ];
    for named in elsewhere {
        assert_eq!(led(here, here, named), None, "{named}");
        assert_eq!(led(share, share, named), None, "{named} from a share");
    }
    let leads = |root: &Path, named: &str, to: &str| {
        let from = root.join(".git").join("worktrees");
        assert_eq!(led(root, &from, named), Some(PathBuf::from(to)), "{named}");
    };
    leads(here, "../modules/inner", r"C:\repo\.git\modules\inner");
    leads(here, r"..\..\..\..\..\x", r"C:\x");
    leads(here, "C:/main/.git", r"C:\main\.git");
    leads(here, "/main/.git", r"C:\main\.git");
    leads(share, "../../../../x", r"\\server\share\x");
    leads(share, "//SERVER/Share/x", r"\\SERVER\Share\x");
    leads(share, r"\\?\UNC\server\share\x", r"\\?\UNC\server\share\x");
    leads(share, "C:/main/.git", r"C:\main\.git");
}

/// 验证不跟随指向其他服务器的记录。
#[cfg(windows)]
#[test]
fn no_server_is_asked_for_what_the_records_name() {
    let records = top().join(".git");
    let outside = |path: &PathBuf| path.to_string_lossy().starts_with(r"\\");
    let no_marks = |fs: &FakeFs| {
        let scan = scan(fs, &top(), &[], &mut Compared::default());
        assert!(scan.unwrap().records.is_none());
        let entries = [listed("repo", EntryKind::Dir)];
        let scan = scan_with_none_known(fs, top().parent().unwrap(), &entries);
        assert!(scan.items.is_empty());
    };
    let asked = |fs: &FakeFs, what: &str| {
        assert!(!fs.read_paths().iter().any(outside), "{what} is read");
        assert!(!fs.statted().iter().any(outside), "{what} is looked at");
    };

    let fs = FakeFs::new();
    fs.insert_dir(top(), vec![listed(".git", EntryKind::File)]);
    fs.set_content(&records, b"gitdir: //server/share/x\n".to_vec());
    no_marks(&fs);
    asked(&fs, "gitdir");

    let fs = made_up(&["a.txt"]);
    fs.set_content(records.join("commondir"), b"//server/share/x\n".to_vec());
    no_marks(&fs);
    asked(&fs, "commondir");

    let fs = made_up(&["a.txt"]);
    fs.set_content(
        records.join("objects").join("info").join("alternates"),
        b"../more\n\\\\server\\share\\x\n".to_vec(),
    );
    no_marks(&fs);
    asked(&fs, "alternates");

    let fs = made_up(&["a.txt"]);
    fs.set_content(records.join("HEAD"), b"ref: //server/share/x\n".to_vec());
    let scan = scan(&*fs, &top(), &[], &mut Compared::default());
    assert!(scan.unwrap().records.is_some());
    asked(&fs, "HEAD");
}

#[cfg(windows)]
fn scan_with_none_known(fs: &FakeFs, dir: &Path, entries: &[Entry]) -> VcsScan {
    scan(fs, dir, entries, &mut Compared::default()).unwrap()
}

#[test]
fn records_that_cant_be_read_now_are_told_from_none() {
    let fs = FakeFs::new();
    let records = top().join(".git");
    fs.insert_dir(&records, vec![listed("index", EntryKind::File)]);
    let entries = [listed("a.txt", EntryKind::File)];
    let look = || scan(&*fs, &top(), &entries, &mut Compared::default());
    assert_eq!(look().unwrap_err(), Unread);
    fs.set_content(records.join("index"), index_of(&["a.txt"]));
    let marks = by_name(look().unwrap());
    assert_eq!(marks.len(), 0, "without a branch only the index is known");
    let mut compared = Compared::default();
    let stale = || true;
    let mut given_up = Scanner::new(&*fs, &mut compared, &stale);
    let given_up = given_up.scan(&top(), &entries, &|_| Seen::New, &mut |_| {});
    assert_eq!(given_up.unwrap_err(), Unread);
}

/// 一个批次内的多层目录共用索引读取。
#[test]
fn the_index_is_read_once_for_all_folders() {
    let fs = made_up(&["a.txt", "src/b.txt", "src/deep/c.txt"]);
    let mut compared = Compared::default();
    let stale = || false;
    let mut scanner = Scanner::new(&*fs, &mut compared, &stale);
    let src = top().join("src");
    let deep = src.join("deep");
    for (dir, name) in [(top(), "a.txt"), (src, "b.txt"), (deep, "c.txt")] {
        let entries = [
            listed(name, EntryKind::File),
            listed("new.txt", EntryKind::File),
        ];
        let scan = scanner.scan(&dir, &entries, &|_| Seen::New, &mut |_| {});
        let marks = by_name(scan.unwrap());
        let want = told([(name, VcsStatus::Added), ("new.txt", VcsStatus::Untracked)]);
        assert_eq!(marks, want);
    }
    let index = top().join(".git").join("index");
    let read = fs.read_paths();
    assert_eq!(read.iter().filter(|path| **path == index).count(), 1);
}

#[test]
fn folders_are_found_in_the_index_in_any_case() {
    let fs = made_up(&[
        "Src/a.txt",
        "src2/a.txt",
        "stra\u{df}e/a.txt",
        "\u{212a}/a.txt",
    ]);
    fs.set_folds_case(true);
    let entries = [listed("A.txt", EntryKind::File)];
    for folder in ["sRC", "SRC2", "STRA\u{1e9e}E", "k"] {
        let dir = top().join(folder);
        let scan = scan(&*fs, &dir, &entries, &mut Compared::default());
        let marks = by_name(scan.unwrap());
        assert_eq!(marks, told([("A.txt", VcsStatus::Added)]), "{folder}");
    }
    let dir = top().join("sr");
    let scan = scan(&*fs, &dir, &entries, &mut Compared::default());
    let marks = by_name(scan.unwrap());
    assert_eq!(marks, told([("A.txt", VcsStatus::Untracked)]));
}

/// 构造不依赖 SVN 客户端的工作副本数据库。
fn subversion(rows: &[String], actual: &[&str]) -> tempfile::TempDir {
    let made = tempfile::tempdir().unwrap();
    std::fs::create_dir(made.path().join(".svn")).unwrap();
    let database = Database::create(&made.path().join(".svn/wc.db"))
        .expect("the system has SQLite where the tests run");
    let run = |text: String| {
        let text = std::ffi::CString::new(text).unwrap();
        database.rows(&text, &[], |_| Some(())).expect("runs");
    };
    run(
        "CREATE TABLE nodes (wc_id INTEGER, local_relpath TEXT, op_depth INTEGER, \
         parent_relpath TEXT, presence TEXT, kind TEXT, translated_size INTEGER, \
         last_mod_time INTEGER, checksum TEXT, properties BLOB, \
         PRIMARY KEY (wc_id, local_relpath, op_depth))"
            .into(),
    );
    run(
        "CREATE TABLE actual_node (wc_id INTEGER, local_relpath TEXT, parent_relpath TEXT, \
         properties BLOB, conflict_data BLOB, PRIMARY KEY (wc_id, local_relpath))"
            .into(),
    );
    run("BEGIN".into());
    for row in rows {
        run(format!(
            "INSERT INTO nodes (wc_id, local_relpath, op_depth, presence, kind, translated_size, \
             last_mod_time, checksum, properties) VALUES (1, {row})"
        ));
    }
    for row in actual {
        run(format!(
            "INSERT INTO actual_node (wc_id, local_relpath, conflict_data, properties) \
             VALUES (1, {row})"
        ));
    }
    run("COMMIT".into());
    made
}

/// 模拟特定操作层的文件大小、时间和内容记录。
fn versioned(path: &str, layer: u32, text: &str, when: SystemTime) -> String {
    let sum = crate::format::hex(&Sha1::digest(text));
    let micros = nanos_of(when) / 1000;
    format!(
        "'{path}', {layer}, 'normal', 'file', {}, {micros}, '$sha1${sum}', NULL",
        text.len()
    )
}

#[test]
fn a_subversion_working_copy_is_read() {
    use VcsStatus::{Added, Conflicted, Modified, Untracked};
    let then = SystemTime::now() - Duration::from_secs(100);
    let folder = |path: &str, layer: u32, presence: &str, properties: &str| {
        format!("'{path}', {layer}, '{presence}', 'dir', NULL, NULL, NULL, {properties}")
    };
    let made = subversion(
        &[
            folder("", 0, "normal", "'(svn:ignore 12 *.log\n#bak#\n)'"),
            folder("src", 0, "normal", "NULL"),
            folder("src/deep", 0, "normal", "NULL"),
            folder("Gone", 0, "normal", "NULL"),
            folder("Gone", 1, "base-deleted", "NULL"),
            folder("fresh", 1, "normal", "NULL"),
            folder("fine", 0, "normal", "NULL"),
            folder("clash", 0, "normal", "NULL"),
            versioned("kept.txt", 0, "kept\n", then),
            versioned("touched.txt", 0, "same\n", then),
            versioned("changed.txt", 0, "before\n", then),
            versioned("size.txt", 0, "before\n", then),
            versioned("properties.txt", 0, "p\n", then),
            versioned("new.txt", 1, "new\n", then),
            versioned("fresh/in.txt", 1, "in\n", then),
            versioned("fine/in.txt", 0, "in\n", then),
            versioned("clash/in.txt", 0, "in\n", then),
            versioned("src/deep/one.txt", 0, "one\n", then),
        ],
        &[
            "'properties.txt', NULL, '(svn:executable 1 *)'",
            "'clash/in.txt', '(conflict)', NULL",
        ],
    );
    let dir = made.path();
    for (name, text) in [
        ("kept.txt", "kept\n"),
        ("touched.txt", "same\n"),
        ("changed.txt", "behind\n"),
        ("size.txt", "longer than before\n"),
        ("properties.txt", "p\n"),
        ("new.txt", "new\n"),
        ("fresh/in.txt", "in\n"),
        ("fine/in.txt", "in\n"),
        ("clash/in.txt", "in\n"),
        ("src/deep/one.txt", "two\n"),
        ("loose.txt", "loose\n"),
        ("some.log", "ignored\n"),
        ("#bak#", "ignored\n"),
        ("Thumbs.db", "ignored\n"),
        ("elsewhere/.svn/wc.db", "another working copy\n"),
    ] {
        write(dir, name, text);
    }
    for name in ["kept.txt", "properties.txt", "fine/in.txt", "clash/in.txt"] {
        std::fs::File::options()
            .write(true)
            .open(dir.join(name))
            .unwrap()
            .set_modified(then)
            .unwrap();
    }
    assert_eq!(
        marks(dir),
        told([
            ("changed.txt", Modified),
            ("size.txt", Modified),
            ("properties.txt", Modified),
            ("new.txt", Added),
            ("fresh", Added),
            ("clash", Conflicted),
            ("src", Modified),
            ("loose.txt", Untracked),
        ])
    );
    assert_eq!(unchanged(dir), ["fine", "kept.txt", "touched.txt"]);
    assert_eq!(marks(&dir.join("src")), told([("deep", Modified)]));
    assert_eq!(marks(&dir.join("clash")), told([("in.txt", Conflicted)]));
    assert_eq!(mark_of(dir), Some(Conflicted));
}

#[test]
fn a_subversion_working_copy_is_told_as_a_whole() {
    let folder = |path: &str, layer: u32, presence: &str| {
        format!("'{path}', {layer}, '{presence}', 'dir', NULL, NULL, NULL, NULL")
    };
    let whole = |rows: &[String], actual: &[&str]| {
        let made = subversion(rows, actual);
        for name in ["a", "b"] {
            if rows.iter().any(|row| row.contains(&format!("'{name}'"))) {
                std::fs::create_dir(made.path().join(name)).unwrap();
            }
        }
        mark_of(made.path())
    };
    let top = || folder("", 0, "normal");
    assert_eq!(whole(&[top()], &[]), Some(VcsStatus::Unchanged));
    let with = |row: String| [top(), folder("a", 0, "normal"), row];
    let changed = Some(VcsStatus::Modified);
    assert_eq!(whole(&with(folder("b", 1, "normal")), &[]), changed);
    assert_eq!(whole(&with(folder("a", 1, "base-deleted")), &[]), changed);
    let properties = ["'', NULL, '(svn:ignore 1 *)'"];
    let fine = with(folder("b", 0, "normal"));
    assert_eq!(whole(&fine, &properties), changed);
    assert_eq!(whole(&fine, &[]), Some(VcsStatus::Unchanged));
    assert_eq!(whole(&with(folder("b", 0, "incomplete")), &[]), None);
}

/// 从同一工作树同时测试未跟踪文件、忽略规则、跨层变动、缓存复用及索引失效。
#[test]
fn badge_recheck_preserves_other_folders_and_handles_untracked_files() {
    let temp = repository(&[]);
    let dir = temp.path();
    let mut cache = Compared::for_badges();
    let src = [RealFs.stat(&dir.join("src")).unwrap()];
    let initial = scan(&RealFs, dir, &src, &mut cache).unwrap();
    assert_eq!(initial.items["src"], VcsStatus::Unchanged);
    let check = |cache: &mut Compared| {
        cache
            .recheck(&RealFs, dir, &src, &|| false, &mut |_| {})
            .unwrap()
            .items["src"]
    };
    write(dir, "src/deep/temp.log", "temporary");
    assert_eq!(check(&mut cache), VcsStatus::Unchanged);
    write(dir, "src/deep/new.txt", "new");
    assert_eq!(check(&mut cache), VcsStatus::Modified);
    assert_eq!(mark_with_badges(dir), Some(VcsStatus::Modified));
    std::fs::remove_file(dir.join("src/deep/new.txt")).unwrap();
    assert_eq!(check(&mut cache), VcsStatus::Unchanged);
    git(dir, &["rm", "-q", "src/main.rs"]);
    let refresh = scan(&RealFs, dir, &src, &mut Compared::for_badges()).unwrap();
    assert_eq!(refresh.items["src"], VcsStatus::Modified);
}

fn mark_with_badges(dir: &Path) -> Option<VcsStatus> {
    let entry = RealFs.stat(dir).unwrap();
    scan(
        &RealFs,
        dir.parent().unwrap(),
        &[entry],
        &mut Compared::for_badges(),
    )
    .unwrap()
    .items
    .into_values()
    .next()
}

/// 可重复的本机性能检查，分别计时初始解析和局部复查，不包含构建测试数据所需时间。
#[test]
#[ignore = "创建一万个临时文件，按需执行"]
fn badge_benchmark() {
    let made = tempfile::tempdir().unwrap();
    let dir = made.path();
    git(dir, &["init", "-q"]);
    for i in 0..100 {
        for j in 0..100 {
            write(dir, &format!("mod{i:03}/f{j:03}.txt"), "original\r\n");
        }
    }
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "创建一万文件的性能测试基线"]);
    measure_badges(dir, "Git");
}

/// 在临时 SQLite 库中模拟同样布局的已检出文件，用实际修改时间和大小做比较。
#[test]
#[ignore = "创建一万个临时文件，按需执行"]
fn svn_badge_benchmark() {
    let mut rows = vec!["'', 0, 'normal', 'dir', NULL, NULL, NULL, NULL".to_owned()];
    let when = SystemTime::now() - Duration::from_secs(100);
    for i in 0..100 {
        rows.push(format!(
            "'mod{i:03}', 0, 'normal', 'dir', NULL, NULL, NULL, NULL"
        ));
        for j in 0..100 {
            rows.push(versioned(
                &format!("mod{i:03}/f{j:03}.txt"),
                0,
                "original\r\n",
                when,
            ));
        }
    }
    let made = subversion(&rows, &[]);
    let dir = made.path();
    for i in 0..100 {
        for j in 0..100 {
            let name = format!("mod{i:03}/f{j:03}.txt");
            write(dir, &name, "original\r\n");
            std::fs::File::options()
                .write(true)
                .open(dir.join(name))
                .unwrap()
                .set_modified(when)
                .unwrap();
        }
    }
    measure_badges(dir, "SVN");
}

fn measure_badges(dir: &Path, kind: &str) {
    let entries: Vec<Entry> = RealFs.read_dir(dir).unwrap().flatten().collect();
    let mut cache = Compared::for_badges();
    let start = std::time::Instant::now();
    let first = scan(&RealFs, dir, &entries, &mut cache).unwrap();
    let initial = start.elapsed();
    assert_eq!(first.items.len(), 100);
    assert!(
        first
            .items
            .values()
            .all(|status| *status == VcsStatus::Unchanged)
    );
    let sub = [RealFs.stat(&dir.join("mod012")).unwrap()];
    let mut times = Vec::new();
    for i in 0..11 {
        write(dir, "mod012/f034.txt", &format!("edit {i}\r\n"));
        let start = std::time::Instant::now();
        let scan = cache
            .recheck(&RealFs, dir, &sub, &|| false, &mut |_| {})
            .unwrap();
        times.push(start.elapsed());
        assert_eq!(scan.items["mod012"], VcsStatus::Modified);
    }
    times.sort();
    println!(
        "{kind} 10000, first {initial:?}, incremental median {:?}",
        times[5]
    );
}
