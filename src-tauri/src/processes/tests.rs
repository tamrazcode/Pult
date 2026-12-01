use std::process::{Command, Stdio};
use std::time::Duration;

use super::registry::{ProcessMeta, ProcessRegistry};
use super::{global_registry, kill_process, process_tree};

#[test]
fn registry_keeps_role_and_owner_metadata() {
    let registry = ProcessRegistry::new();
    let meta = ProcessMeta::new("agent")
        .with_label("Claude")
        .with_thread("th-1")
        .with_run("run-1")
        .with_instance("claude");
    registry.register(4242, meta.clone());
    let stored = registry.get(4242).expect("stored meta");
    assert_eq!(stored.role, meta.role);
    assert_eq!(stored.label, meta.label);
    assert_eq!(stored.thread_id, meta.thread_id);
    assert!(stored.started_at.is_some());
    registry.unregister(4242);
    assert!(registry.get(4242).is_none());
}

#[test]
fn tree_starts_with_this_process_and_is_not_killable() {
    let tree = process_tree();
    let root = tree.first().expect("pult-core node");
    assert_eq!(root.pid, std::process::id());
    assert_eq!(root.role, "core");
    assert!(!root.killable);
}

#[test]
fn direct_children_and_live_pids_track_a_native_child() {
    #[cfg(windows)]
    let mut child = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new("cmd")
            .args(["/c", "ping -n 30 127.0.0.1 >nul"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn child")
    };
    #[cfg(not(windows))]
    let mut child = Command::new("sh")
        .args(["-c", "sleep 30"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn child");
    let pid = child.id();
    std::thread::sleep(Duration::from_millis(250));

    let children =
        super::direct_children_since(std::process::id(), crate::events::now_millis() - 10_000);
    assert!(
        children.iter().any(|(child_pid, _)| *child_pid == pid),
        "native child must be visible: {children:?}"
    );
    assert!(super::live_pids(&[pid]).contains(&pid));

    let _ = child.kill();
    let _ = child.wait();
    std::thread::sleep(Duration::from_millis(250));
    assert!(!super::live_pids(&[pid]).contains(&pid));
}

#[test]
fn kill_refuses_core_and_foreign_processes() {
    let error = kill_process(std::process::id()).unwrap_err();
    assert_eq!(error.code(), "processes.core");
    let error = kill_process(4_000_000_000).unwrap_err();
    assert_eq!(error.code(), "processes.not_managed");
}

#[test]
fn a_registered_child_is_visible_with_its_owner_and_can_be_killed() {
    #[cfg(windows)]
    let mut child = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new("cmd")
            .args(["/c", "ping -n 30 127.0.0.1 >nul"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn child")
    };
    #[cfg(not(windows))]
    let mut child = Command::new("sh")
        .args(["-c", "sleep 30"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn child");
    let pid = child.id();
    super::register_process(
        pid,
        ProcessMeta::new("terminal")
            .with_label("test terminal")
            .with_thread("th-test"),
    );
    std::thread::sleep(Duration::from_millis(250));

    let tree = process_tree();
    let node = find(&tree, pid).expect("registered child in tree");
    assert_eq!(node.role, "terminal");
    assert_eq!(node.label.as_deref(), Some("test terminal"));
    assert_eq!(node.thread_id.as_deref(), Some("th-test"));
    assert!(node.killable);

    kill_process(pid).expect("kill registered child");
    let _ = child.wait();
    assert!(global_registry().get(pid).is_none());
}

#[test]
fn a_reused_pid_with_a_different_start_time_is_not_killable() {
    #[cfg(windows)]
    let mut child = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new("cmd")
            .args(["/c", "ping -n 30 127.0.0.1 >nul"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn child")
    };
    #[cfg(not(windows))]
    let mut child = Command::new("sh")
        .args(["-c", "sleep 30"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn child");
    let pid = child.id();
    let mut meta = ProcessMeta::new("terminal").with_thread("th-test");
    meta.started_at = Some(0);
    super::register_process(pid, meta);
    std::thread::sleep(Duration::from_millis(250));

    let node = find(&process_tree(), pid).expect("child in tree");
    assert_eq!(node.role, "other");
    assert!(!node.killable);
    let error = kill_process(pid).unwrap_err();
    assert_eq!(error.code(), "processes.denied");

    let _ = child.kill();
    let _ = child.wait();
    global_registry().unregister(pid);
}

#[cfg(windows)]
#[test]
fn adopted_children_join_the_kill_on_close_job() {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut child = Command::new("cmd")
        .args(["/c", "ping -n 30 127.0.0.1 >nul"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn child");
    let pid = child.id();
    super::job::adopt(pid);
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        super::job::is_member(pid),
        "a spawned child must live inside the app job, or it can outlive Pult"
    );
    let _ = child.kill();
    let _ = child.wait();
}

fn find(nodes: &[super::ProcessNode], pid: u32) -> Option<super::ProcessNode> {
    for node in nodes {
        if node.pid == pid {
            return Some(node.clone());
        }
        if let Some(found) = find(&node.children, pid) {
            return Some(found);
        }
    }
    None
}

#[test]
fn p3_3_unix_kill_group_args_targets_negative_pgid() {
    assert_eq!(
        super::unix_kill_group_args("-TERM", 4321),
        ["-TERM".to_string(), "--".to_string(), "-4321".to_string()]
    );
    assert_eq!(
        super::unix_kill_group_args("-KILL", 9876),
        ["-KILL".to_string(), "--".to_string(), "-9876".to_string()]
    );
}

#[cfg(unix)]
#[test]
fn p3_3_unix_kill_process_terminates_process_group_descendants() {
    use std::os::unix::process::CommandExt;

    let pid_file = std::env::temp_dir().join(format!("pult-p3-3-pgid-{}.pid", std::process::id()));
    let _ = std::fs::remove_file(&pid_file);
    let script = format!("sleep 30 & echo $! > "{}"; wait", pid_file.display());
    let mut child = Command::new("sh")
        .args(["-c", &script])
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn process group leader");
    let pid = child.id();
    super::register_process(pid, ProcessMeta::new("terminal").with_label("pgid-test"));

    let mut grandchild_pid: Option<u32> = None;
    for _ in 0..40 {
        if let Ok(raw) = std::fs::read_to_string(&pid_file) {
            if let Ok(parsed) = raw.trim().parse::<u32>() {
                grandchild_pid = Some(parsed);
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let grandchild = grandchild_pid.expect("grandchild pid recorded");
    std::thread::sleep(Duration::from_millis(150));

    kill_process(pid).expect("kill registered process group");
    let _ = child.wait();
    std::thread::sleep(Duration::from_millis(200));
    let alive = Command::new("kill")
        .args(["-0", &grandchild.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let _ = std::fs::remove_file(&pid_file);
    assert!(
        !alive,
        "grandchild {grandchild} must terminate with process group {pid}"
    );
}
