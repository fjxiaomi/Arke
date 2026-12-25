//! 使用独立的临时目录验证工作副本状态，客户端仅负责创建测试数据。

use super::Status::{Changed, Clean};
use super::*;
use std::path::Path;
use std::process::Command;

fn command(name: &str, dir: &Path) -> Option<Command> {
    let mut command = Command::new(name);
    command.current_dir(dir);
    crate::platform::sys::without_console(&mut command);
    Some(command)
}

fn output(cmd: &mut Command) -> Option<Vec<u8>> {
    let output = cmd.output().ok()?;
    output.status.success().then_some(output.stdout)
}

fn read(dir: &Path) -> Badges {
    let (changes, _wake) = Changes::new();
    let mut worker = Worker::new(dir.to_owned(), changes, Visible::default());
    let (tx, _rx) = flume::unbounded();
    let mut badges = Badges::new();
    worker.read(&tx).unwrap().apply(&mut badges);
    badges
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
    assert_eq!(read(tmp.path())["repo"], Clean);
    std::fs::write(sub.join("a.txt"), b"a\r\n").unwrap();
    std::fs::write(dir.join(".gitignore"), b"*.tmp\r\n").unwrap();
    std::fs::write(sub.join("ignored.tmp"), b"").unwrap();
    output(command("git", &dir).unwrap().args(["add", "--", "."])).unwrap();
    assert_eq!(read(tmp.path())["repo"], Changed);
    assert_eq!(read(&dir)["子 目录"], Changed);
    let states = read(&sub);
    assert_eq!(states["a.txt"], Changed);
    assert!(!states.contains_key("ignored.tmp"));
    assert!(read(&dir.join(".git")).is_empty());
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
    assert_eq!(read(parent)["wc"], Clean);
    let (changes, wake) = Changes::new();
    let mut worker = Worker::new(dir.clone(), changes, Visible::default());
    let (tx, _rx) = flume::unbounded();
    let mut badges = Badges::new();
    worker.read(&tx).unwrap().apply(&mut badges);
    let start = Instant::now();
    std::fs::write(dir.join("new.txt"), "new").unwrap();
    wake.recv_timeout(Duration::from_secs(4)).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let update = worker.read(&tx).unwrap();
    assert!(update.names.is_some());
    update.apply(&mut badges);
    assert_eq!(badges["new.txt"], Changed);
    println!("SVN event to status {:?}", start.elapsed());
    std::fs::remove_file(dir.join("new.txt")).unwrap();
    drop(worker);
    let sub = dir.join("子 目录");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(sub.join("a & b.txt"), b"a\r\n").unwrap();
    output(command("svn", &dir).unwrap().args(["add", "子 目录"])).unwrap();
    assert_eq!(read(parent)["wc"], Changed);
    assert_eq!(read(&sub)["a & b.txt"], Changed);
}

/// 走真实系统监听，确认深层的写入只复查相应子树，且修改后还原不会残留红标。
fn check_events(dir: &Path) {
    let (changes, wake) = Changes::new();
    let mut worker = Worker::new(dir.to_owned(), changes, Visible::default());
    let (tx, _rx) = flume::unbounded();
    let mut statuses = Badges::new();
    worker.read(&tx).unwrap().apply(&mut statuses);
    assert_eq!(statuses["src"], Clean);
    assert_eq!(statuses["other.txt"], Clean);
    for (content, expected) in [("edited file\r\n", Changed), ("initial\r\n", Clean)] {
        let start = Instant::now();
        std::fs::write(dir.join("src/a.txt"), content).unwrap();
        wake.recv_timeout(Duration::from_secs(4))
            .expect("file event");
        std::thread::sleep(Duration::from_millis(100));
        while wake.try_recv().is_ok() {}
        let update = worker.read(&tx).unwrap();
        let names = update.names.as_ref().expect("incremental");
        assert!(names.contains("src"));
        assert!(!names.contains("other.txt"));
        update.apply(&mut statuses);
        println!("event to status {expected:?} {:?}", start.elapsed());
        assert_eq!(statuses["src"], expected);
        assert_eq!(statuses["other.txt"], Clean);
    }
}

/// 在临时仓库中切换分支并暂存文件，核对工作树以外的管理记录也能被监听。
#[test]
#[ignore = "需要本机 Git"]
fn live_git_events() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let git = |args: &[&str]| {
        let mut cmd = command("git", dir).unwrap();
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", dir.join("no-config"));
        output(
            cmd.args([
                "-c",
                "user.name=Tester",
                "-c",
                "user.email=test@example.com",
                "-c",
                "core.autocrlf=false",
            ])
            .args(args),
        )
        .unwrap();
    };
    git(&["init", "-b", "main"]);
    std::fs::create_dir(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/a.txt"), "initial\r\n").unwrap();
    std::fs::write(dir.join("other.txt"), "initial\r\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "创建文件监听测试基线"]);
    check_events(dir);
    let (changes, wake) = Changes::new();
    let mut worker = Worker::new(dir.join("src"), changes, Visible::default());
    let (tx, _rx) = flume::unbounded();
    let mut statuses = Badges::new();
    worker.read(&tx).unwrap().apply(&mut statuses);
    let mut refresh = |expected| {
        wake.recv_timeout(Duration::from_secs(4))
            .expect("metadata event");
        std::thread::sleep(Duration::from_millis(100));
        while wake.try_recv().is_ok() {}
        let update = worker.read(&tx).unwrap();
        assert!(update.names.is_none());
        update.apply(&mut statuses);
        assert_eq!(statuses["a.txt"], expected);
    };
    git(&["checkout", "-b", "topic"]);
    refresh(Clean);
    std::fs::write(dir.join("src/a.txt"), "content\r\n").unwrap();
    git(&["add", "src/a.txt"]);
    refresh(Changed);
    git(&["commit", "-m", "提交测试文件并核对角标恢复"]);
    refresh(Clean);
    git(&["checkout", "main"]);
    refresh(Clean);
}

/// 并排放置的多个仓库分别报告状态，单个仓库失败不影响其他仓库。
#[test]
#[ignore = "需要本机 Git"]
fn live_sibling_roots() {
    let temp = tempfile::tempdir().unwrap();
    for name in ["a", "b", "c"] {
        output(command("git", temp.path()).unwrap().args(["init", name])).unwrap();
    }
    std::fs::write(temp.path().join("b/untracked"), "new").unwrap();
    let badges = read(temp.path());
    assert_eq!(badges["a"], Clean);
    assert_eq!(badges["b"], Changed);
    assert_eq!(badges["c"], Clean);
}

/// 打开同一目录的两个窗格复用一个任务，最后一个关闭后只留下可直接显示的结果。
#[gpui::test]
fn shared_cache_reuses_one_reader_and_releases_it_on_leave(cx: &mut gpui::TestAppContext) {
    use super::super::RepositoryCache;
    let tmp = tempfile::tempdir().unwrap();
    let directory = tmp.path();
    let weak = cx.update(|cx| {
        let first = RepositoryCache::open(directory, cx);
        let second = RepositoryCache::open(directory, cx);
        assert_eq!(first.entity_id(), second.entity_id());
        first
            .read(cx)
            .badges
            .borrow_mut()
            .insert(Arc::from("src"), Changed);
        assert_eq!(second.read(cx).badges.borrow()["src"], Changed);
        first.downgrade()
    });
    cx.run_until_parked();
    assert!(weak.upgrade().is_none());
    cx.update(|cx| {
        let again = RepositoryCache::open(directory, cx);
        assert_eq!(again.read(cx).badges.borrow()["src"], Changed);
        let other = RepositoryCache::open(&directory.join("elsewhere"), cx);
        assert!(other.read(cx).badges.borrow().is_empty());
    });
}
