//! 协议解析和临时工作副本验证。只使用临时目录，不修改用户的工作副本。

use super::Status::{Changed, Clean, Conflict};
use super::*;

#[test]
fn git_paths_and_conflicts_roll_up_to_their_own_ancestors() {
    let tracked = "未变化.txt\0子目录/a b.txt\0子目录/冲突.txt\0";
    for xy in ["DD", "AU", "UD", "UA", "DU", "AA", "UU"] {
        let changed = format!(
            "{xy} 项目/子目录/冲突.txt\0 M 项目/子目录/a b.txt\0D  项目/删除/旧.txt\0?? 项目/新建\0!! 项目/忽略\0"
        );
        let states = git_badges(
            tracked.as_bytes(),
            changed.as_bytes(),
            Path::new("项目"),
            Scope::Tree,
        )
        .unwrap();
        assert_eq!(states[Path::new("未变化.txt")], Clean);
        assert_eq!(states[Path::new("子目录/a b.txt")], Changed);
        assert_eq!(states[Path::new("子目录/冲突.txt")], Conflict);
        assert_eq!(states[Path::new("子目录")], Conflict);
        assert_eq!(states[Path::new("删除")], Changed);
        assert_eq!(states[Path::new("新建")], Changed);
        assert_eq!(states[Path::new("")], Conflict);
        assert!(!states.contains_key(Path::new("忽略")));
    }
}

#[test]
fn svn_recognizes_property_and_tree_conflicts_and_decodes_names() {
    let xml = r#"<status><target path=".">
        <entry path="."><wc-status item="normal" props="none"/></entry>
        <entry path="a &amp; b"><wc-status item="normal" props="normal"/></entry>
        <entry path="目录/内容"><wc-status item="conflicted" props="none"/></entry>
        <entry path="目录/属性"><wc-status item="normal" props="conflicted"/></entry>
        <entry path="目录/树"><wc-status item="missing" tree-conflicted="true"/></entry>
        <entry path="目录"><wc-status item="normal" props="modified"/></entry>
        <entry path="属性"><wc-status item="normal" props="modified"/></entry>
        <entry path="新增"><wc-status item="unversioned" props="none"/></entry>
        <entry path="忽略"><wc-status item="ignored" props="none"/></entry>
    </target></status>"#;
    let states = svn_badges(xml.as_bytes(), Scope::Tree).unwrap();
    for name in ["目录/内容", "目录/属性", "目录/树", "目录", ""] {
        assert_eq!(states[Path::new(name)], Conflict);
    }
    let direct = svn_badges(xml.as_bytes(), Scope::Children).unwrap();
    assert_eq!(direct[Path::new("目录")], Conflict);
    assert!(!direct.contains_key(Path::new("目录/树")));
    assert_eq!(states[Path::new("a & b")], Clean);
    assert_eq!(states[Path::new("属性")], Changed);
    assert_eq!(states[Path::new("新增")], Changed);
    assert!(!states.contains_key(Path::new("忽略")));
    assert!(svn_badges(b"<status>", Scope::Tree).is_none());
    assert_eq!(
        svn_badges(xml.as_bytes(), Scope::Root).unwrap(),
        Badges::from([(PathBuf::new(), Conflict)])
    );
}

/// 需要 Git 命令行。验证上级目录的根图标、中文子路径和忽略规则。
#[test]
#[ignore = "需要本机 Git"]
fn live_git_worktree() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("repo");
    let sub = dir.join("子 目录");
    std::fs::create_dir_all(&sub).unwrap();
    output(command("git", &dir).unwrap().arg("init")).unwrap();
    let items = [Entry::new("repo", EntryKind::Dir, 0, None, 0)];
    assert_eq!(
        scan(tmp.path(), &items, false, || false).0[Path::new("repo")],
        Clean
    );
    std::fs::write(sub.join("a.txt"), b"a\r\n").unwrap();
    std::fs::write(dir.join(".gitignore"), b"*.tmp\r\n").unwrap();
    std::fs::write(sub.join("ignored.tmp"), b"").unwrap();
    output(command("git", &dir).unwrap().args(["add", "--", "."])).unwrap();
    assert_eq!(
        scan(tmp.path(), &items, false, || false).0[Path::new("repo")],
        Changed
    );
    let expanded = scan(tmp.path(), &items, true, || false).0;
    assert_eq!(expanded[Path::new("repo/子 目录/a.txt")], Changed);
    let states = scan(&sub, &[], false, || false).0;
    assert_eq!(states[Path::new("a.txt")], Changed);
    assert!(!states.contains_key(Path::new("ignored.tmp")));
    assert!(scan(&dir.join(".git"), &[], false, || false).0.is_empty());
}

/// 需要 SVN 客户端和 svnadmin，检出空仓库后仅在工作副本中添加文件。
#[test]
#[ignore = "需要本机 SVN 和 svnadmin"]
fn live_svn_working_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let parent = tmp.path();
    output(
        command("svnadmin", parent)
            .unwrap()
            .args(["create", "store"]),
    )
    .unwrap();
    let url = format!(
        "file:///{}",
        parent
            .join("store")
            .to_string_lossy()
            .replace('\\', "/")
            .trim_start_matches('/')
    );
    output(
        command("svn", parent)
            .unwrap()
            .args(["checkout", &url, "wc"]),
    )
    .unwrap();
    let dir = parent.join("wc");
    let items = [Entry::new("wc", EntryKind::Dir, 0, None, 0)];
    assert_eq!(
        scan(parent, &items, false, || false).0[Path::new("wc")],
        Clean
    );
    let sub = dir.join("子 目录");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(sub.join("a & b.txt"), b"a\r\n").unwrap();
    output(command("svn", &dir).unwrap().args(["add", "子 目录"])).unwrap();
    assert_eq!(
        scan(parent, &items, false, || false).0[Path::new("wc")],
        Changed
    );
    assert_eq!(
        scan(&sub, &[], false, || false).0[Path::new("a & b.txt")],
        Changed
    );
}
