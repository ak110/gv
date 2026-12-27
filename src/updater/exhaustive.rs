use super::*;
use std::collections::{HashSet, VecDeque};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum FileContent {
    Absent,
    Original,
    New,
    Partial,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct FsState {
    target: FileContent,
    backup: FileContent,
    extras: [FileContent; 2],
    extra_backups: [FileContent; 2],
    extra_count: usize,
}

impl FsState {
    fn has_recoverable_exe(&self) -> bool {
        matches!(self.target, FileContent::Original | FileContent::New)
            || matches!(self.backup, FileContent::Original | FileContent::New)
    }

    fn all_new(&self) -> bool {
        self.target == FileContent::New
            && self.extras[..self.extra_count]
                .iter()
                .all(|&e| e == FileContent::New)
    }

    fn all_original(&self, initial_extras: [FileContent; 2]) -> bool {
        self.target == FileContent::Original
            && self.backup == FileContent::Absent
            && self.extras[..self.extra_count] == initial_extras[..self.extra_count]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Outcome {
    Ok,
    Fail,
    PartialFail,
}

struct TraceOps {
    state: FsState,
    script: Vec<Outcome>,
    allow_partial: Vec<bool>,
    cursor: usize,
    launched: bool,
    intermediate_states: Vec<FsState>,
    violations: Vec<String>,
}

impl TraceOps {
    fn new(initial: FsState, script: Vec<Outcome>) -> Self {
        Self {
            state: initial,
            script,
            allow_partial: Vec::new(),
            cursor: 0,
            launched: false,
            intermediate_states: vec![initial],
            violations: Vec::new(),
        }
    }

    fn next_outcome(&mut self, partial_possible: bool) -> Outcome {
        let out = self.script.get(self.cursor).copied().unwrap_or(Outcome::Ok);
        self.allow_partial.push(partial_possible);
        self.cursor += 1;
        out
    }

    fn record(&mut self) {
        self.intermediate_states.push(self.state);
        if !self.state.has_recoverable_exe() {
            self.violations
                .push(format!("復旧可能な実行ファイルがない: {:?}", self.state));
        }
    }
}

impl UpdateOps for TraceOps {
    fn extra_count(&self) -> usize {
        self.state.extra_count
    }

    fn extra_name(&self, index: usize) -> String {
        format!("extra-{index}.toml")
    }

    fn target_exists(&self) -> bool {
        self.state.target != FileContent::Absent
    }

    fn backup_exists(&self) -> bool {
        self.state.backup != FileContent::Absent
    }

    fn backup_target(&mut self) -> Result<()> {
        match self.next_outcome(false) {
            Outcome::Ok => {
                if self.state.target != FileContent::Absent
                    && self.state.backup == FileContent::Absent
                {
                    self.state.backup = self.state.target;
                    self.state.target = FileContent::Absent;
                    self.record();
                    Ok(())
                } else {
                    anyhow::bail!("backup_target precondition failed")
                }
            }
            Outcome::Fail | Outcome::PartialFail => {
                self.record();
                anyhow::bail!("backup_target failed")
            }
        }
    }

    fn install_target(&mut self) -> Result<()> {
        match self.next_outcome(true) {
            Outcome::Ok => {
                self.state.target = FileContent::New;
                self.record();
                Ok(())
            }
            Outcome::Fail => {
                self.record();
                anyhow::bail!("install_target failed")
            }
            Outcome::PartialFail => {
                self.state.target = FileContent::Partial;
                self.record();
                anyhow::bail!("install_target partial")
            }
        }
    }

    fn remove_target(&mut self) -> Result<()> {
        match self.next_outcome(false) {
            Outcome::Ok => {
                self.state.target = FileContent::Absent;
                self.record();
                Ok(())
            }
            Outcome::Fail | Outcome::PartialFail => {
                self.record();
                anyhow::bail!("remove_target failed")
            }
        }
    }

    fn restore_target(&mut self) -> Result<()> {
        match self.next_outcome(false) {
            Outcome::Ok => {
                if self.state.backup != FileContent::Absent
                    && self.state.target == FileContent::Absent
                {
                    self.state.target = self.state.backup;
                    self.state.backup = FileContent::Absent;
                    self.record();
                    Ok(())
                } else {
                    anyhow::bail!("restore_target precondition failed")
                }
            }
            Outcome::Fail | Outcome::PartialFail => {
                self.record();
                anyhow::bail!("restore_target failed")
            }
        }
    }

    fn extra_exists(&self, index: usize) -> bool {
        self.state.extras[index] != FileContent::Absent
    }

    fn backup_extra(&mut self, index: usize) -> Result<()> {
        match self.next_outcome(false) {
            Outcome::Ok => {
                self.state.extra_backups[index] = self.state.extras[index];
                self.state.extras[index] = FileContent::Absent;
                self.record();
                Ok(())
            }
            Outcome::Fail | Outcome::PartialFail => {
                self.record();
                anyhow::bail!("backup_extra failed")
            }
        }
    }

    fn install_extra(&mut self, index: usize) -> Result<()> {
        match self.next_outcome(true) {
            Outcome::Ok => {
                self.state.extras[index] = FileContent::New;
                self.record();
                Ok(())
            }
            Outcome::Fail => {
                self.record();
                anyhow::bail!("install_extra failed")
            }
            Outcome::PartialFail => {
                self.state.extras[index] = FileContent::Partial;
                self.record();
                anyhow::bail!("install_extra partial")
            }
        }
    }

    fn remove_extra(&mut self, index: usize) -> Result<()> {
        match self.next_outcome(false) {
            Outcome::Ok => {
                self.state.extras[index] = FileContent::Absent;
                self.record();
                Ok(())
            }
            Outcome::Fail | Outcome::PartialFail => {
                self.record();
                anyhow::bail!("remove_extra failed")
            }
        }
    }

    fn restore_extra(&mut self, index: usize) -> Result<()> {
        match self.next_outcome(false) {
            Outcome::Ok => {
                self.state.extras[index] = self.state.extra_backups[index];
                self.state.extra_backups[index] = FileContent::Absent;
                self.record();
                Ok(())
            }
            Outcome::Fail | Outcome::PartialFail => {
                self.record();
                anyhow::bail!("restore_extra failed")
            }
        }
    }

    fn remove_extra_backup(&mut self, index: usize) {
        self.state.extra_backups[index] = FileContent::Absent;
        self.record();
    }

    fn launch_target(&mut self) -> Result<()> {
        if !self.state.all_new() {
            self.violations
                .push(format!("必要な配置が済む前に起動した: {:?}", self.state));
        }
        self.launched = true;
        match self.next_outcome(false) {
            Outcome::Ok => Ok(()),
            Outcome::Fail | Outcome::PartialFail => anyhow::bail!("launch failed"),
        }
    }
}

fn explore_all_outcomes(initial: FsState) -> (usize, HashSet<FsState>, Vec<String>) {
    let mut queue: VecDeque<Vec<Outcome>> = VecDeque::new();
    queue.push_back(Vec::new());
    let mut visited_scripts: HashSet<Vec<Outcome>> = HashSet::new();
    let mut reachable_states: HashSet<FsState> = HashSet::new();
    let mut violations = Vec::new();
    let mut runs = 0usize;

    while let Some(prefix) = queue.pop_front() {
        let mut ops = TraceOps::new(initial, prefix.clone());
        let result = execute_update_with_ops(&mut ops);
        runs += 1;

        for st in &ops.intermediate_states {
            reachable_states.insert(*st);
        }
        violations.extend(ops.violations);
        if result.is_ok() && !ops.state.all_new() {
            violations.push(format!("配置未完了で成功終了した: {:?}", ops.state));
        }
        if result.is_err()
            && !ops.launched
            && prefix.iter().filter(|&&o| o != Outcome::Ok).count() == 1
            && initial.backup == FileContent::Absent
            && !ops.state.all_original(initial.extras)
        {
            violations.push(format!(
                "単一障害のロールバックで新旧が混ざった: prefix={prefix:?} state={:?}",
                ops.state
            ));
        }

        let used = ops.cursor;
        let fail_count = prefix.iter().filter(|&&o| o != Outcome::Ok).count();
        if used > prefix.len() && fail_count < 2 {
            for pos in prefix.len()..used {
                let mut base = prefix.clone();
                base.resize(pos, Outcome::Ok);
                let alts: &[Outcome] = if ops.allow_partial.get(pos).copied().unwrap_or(false) {
                    &[Outcome::Fail, Outcome::PartialFail]
                } else {
                    &[Outcome::Fail]
                };
                for &alt in alts {
                    let mut next = base.clone();
                    next.push(alt);
                    if visited_scripts.insert(next.clone()) {
                        queue.push_back(next);
                    }
                }
            }
        }
    }

    (runs, reachable_states, violations)
}

#[test]
fn update_execution_keeps_recoverable_executable_and_never_mixes_on_rollback() {
    for extra_count in 0..=2 {
        for backup in [FileContent::Absent, FileContent::Original] {
            for mask in 0..(1usize << extra_count) {
                let mut extras = [FileContent::Absent; 2];
                for (i, slot) in extras[..extra_count].iter_mut().enumerate() {
                    *slot = if (mask & (1 << i)) != 0 {
                        FileContent::Original
                    } else {
                        FileContent::Absent
                    };
                }
                let initial = FsState {
                    target: FileContent::Original,
                    backup,
                    extras,
                    extra_backups: [FileContent::Absent; 2],
                    extra_count,
                };
                let (runs, states, violations) = explore_all_outcomes(initial);
                assert!(
                    violations.is_empty(),
                    "extra_count={extra_count} backup={backup:?} mask={mask} runs={runs} violations={violations:?}"
                );
                for crashed_state in states {
                    let (_, _, restart_violations) = explore_all_outcomes(crashed_state);
                    assert!(
                        restart_violations.is_empty(),
                        "再起動後違反: crashed={crashed_state:?} violations={restart_violations:?}"
                    );
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Preparation {
    Download,
    StageExe,
    StageExtra,
    Launch,
    Complete,
}

fn serve_once(body: Vec<u8>, interrupted: bool) -> String {
    use std::io::{BufRead as _, Write as _};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        for line in std::io::BufReader::new(stream.try_clone().unwrap()).lines() {
            if line.unwrap().is_empty() {
                break;
            }
        }
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .unwrap();
        let sent = if interrupted {
            body.len() / 2
        } else {
            body.len()
        };
        stream.write_all(&body[..sent]).unwrap();
    });
    url
}

#[test]
fn preparation_failures_keep_installed_executable() {
    for zipped in [false, true] {
        let mut stops = vec![
            Preparation::Download,
            Preparation::StageExe,
            Preparation::Launch,
            Preparation::Complete,
        ];
        if zipped {
            stops.push(Preparation::StageExtra);
        }
        for stop in stops {
            let root = crate::test_helpers::TempDir::new("bounded_update");
            let work = root.join("work");
            let install = root.join("install");
            std::fs::create_dir(&work).unwrap();
            std::fs::create_dir(&install).unwrap();
            let outside = root.join("unrelated.txt");
            let installed = install.join("gv.exe");
            let backup = installed.with_extension("exe.old");
            std::fs::write(&outside, b"unrelated").unwrap();
            std::fs::write(&installed, b"old").unwrap();
            let blocked = match stop {
                Preparation::StageExe => Some("update.exe"),
                Preparation::StageExtra => Some("extra.txt"),
                _ => None,
            };
            if let Some(name) = blocked {
                std::fs::create_dir(work.join(name)).unwrap();
            }
            let body = if zipped {
                crate::test_helpers::create_test_zip_buffer(&[
                    ("ぐらびゅ.exe", b"new"),
                    ("extra.txt", b"extra"),
                ])
            } else {
                b"new".to_vec()
            };
            let server = serve_once(body, stop == Preparation::Download);
            let info = UpdateInfo {
                current_version: "1.0.0".into(),
                latest_version: "2.0.0".into(),
                download_url: format!("{server}/v2.{}", if zipped { "zip" } else { "exe" }),
                is_newer: true,
            };
            let mut reached_launch = false;
            let result =
                prepare_update_with(&info, &installed, &work, |staged, target, dir, extras| {
                    reached_launch = true;
                    assert_eq!(staged, work.join("update.exe"));
                    assert_eq!(target, installed);
                    assert_eq!(dir, work);
                    assert_eq!(std::fs::read(staged)?, b"new");
                    if zipped {
                        assert_eq!(extras.len(), 1);
                        assert_eq!(std::fs::read(&extras[0])?, b"extra");
                    }
                    if stop == Preparation::Launch {
                        anyhow::bail!("起動失敗");
                    }
                    Ok(())
                });
            assert_eq!(result.is_ok(), stop == Preparation::Complete, "{stop:?}");
            assert_eq!(
                reached_launch,
                matches!(stop, Preparation::Launch | Preparation::Complete)
            );
            assert_eq!(std::fs::read(&installed).unwrap(), b"old", "{stop:?}");
            assert_eq!(std::fs::read(&outside).unwrap(), b"unrelated", "{stop:?}");
            assert_eq!(std::fs::read_dir(&install).unwrap().count(), 1, "{stop:?}");

            std::fs::write(&backup, b"backup").unwrap();
            cleanup_old_exe_at(&installed);
            assert!(!backup.exists());
            assert_eq!(std::fs::read(&installed).unwrap(), b"old");
            assert_eq!(std::fs::read(&outside).unwrap(), b"unrelated");
        }
    }
}
