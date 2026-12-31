//! 設定したコマンドの起動、監視、停止。

use crate::config::Command as Commands;
use crate::log::{Line, Log};
use std::io::Read;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

/// 画面からの指示と、コマンドの終了
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Restart,
    Quit,
    Exited,
}

/// サーバーの状態
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Running,
    Stopping,
    ShuttingDown,
    Exited,
}

/// サーバーの起動と監視
/// `Event::Quit` を受けて停止し終えるまで戻らない。
/// 停止の間に届いた指示は、最後の 1 つに従う。
/// 再起動の前に `reload` でコマンドを読み直し、読めなければ理由をログに示して前のコマンドを使う。
/// 状態が変わるたびに `on_state` を呼ぶ。再起動の指示を受け付けると、必ず `State::Stopping` で呼ぶ。
pub fn run(
    commands: Commands,
    dir: PathBuf,
    log: Arc<Log>,
    reload: impl Fn() -> Result<Commands, String>,
    (sender, receiver): (Sender<Event>, Receiver<Event>),
    on_state: impl Fn(State),
) {
    let mut supervisor = Supervisor {
        commands,
        dir,
        log,
        sender,
        receiver,
        on_state,
    };
    while supervisor.serve() == Next::Restart {
        supervisor.say("サーバーを再起動する");
        match reload() {
            Ok(commands) => supervisor.commands = commands,
            Err(reason) => reason.lines().for_each(|line| supervisor.say(line)),
        }
    }
}

/// 停止した後の動き
#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    Restart,
    Quit,
}

/// 待った結果
enum Waited {
    Exited(u32),
    Asked(Next),
    TimedOut,
}

/// サーバーの起動と停止を受け持つ状態
struct Supervisor<F: Fn(State)> {
    commands: Commands,
    dir: PathBuf,
    log: Arc<Log>,
    sender: Sender<Event>,
    receiver: Receiver<Event>,
    on_state: F,
}

impl<F: Fn(State)> Supervisor<F> {
    /// 1 回分の起動から停止まで
    fn serve(&self) -> Next {
        (self.on_state)(State::Running);
        if let Some(before) = self.spawn(&self.commands.before) {
            match self.wait(&before, None) {
                Waited::Exited(0) | Waited::TimedOut => {}
                Waited::Exited(code) => {
                    self.say(&format!("準備コマンドが終了コード {code} で終わった"))
                }
                Waited::Asked(next) => {
                    drop(before);
                    return self.stop(None, next);
                }
            }
        }
        let server = self.spawn_start();
        let alongside = self.spawn(&self.commands.alongside);
        let asked = server
            .as_ref()
            .and_then(|server| match self.wait(server, None) {
                Waited::Asked(next) => Some(next),
                Waited::Exited(code) => {
                    self.say(&format!(
                        "サーバーが終了コード {code} で終わった（F5 で再起動）"
                    ));
                    None
                }
                Waited::TimedOut => None,
            });
        let next = asked.unwrap_or_else(|| {
            (self.on_state)(State::Exited);
            self.wait_request()
        });
        drop(alongside);
        self.stop(server, next)
    }

    /// 停止コマンドの実行と、サーバーの終了の待機
    fn stop(&self, server: Option<Process>, mut next: Next) -> Next {
        self.show_stopping(next);
        self.say("サーバーを停止する");
        let Some(stop) = self.spawn(&self.commands.stop) else {
            return self.last_request(next);
        };
        let deadline = Instant::now() + Duration::from_secs(self.commands.stop_timeout_sec);
        for process in [Some(stop), server].into_iter().flatten() {
            loop {
                match self.wait(&process, Some(deadline)) {
                    Waited::Exited(_) => break,
                    Waited::Asked(asked) => {
                        next = asked;
                        self.show_stopping(next);
                    }
                    Waited::TimedOut => {
                        self.say("時間内に止まらないため強制終了する");
                        return self.last_request(next);
                    }
                }
            }
        }
        self.last_request(next)
    }

    /// 停止した後の動きに応じた、停止中の状態の通知
    fn show_stopping(&self, next: Next) {
        (self.on_state)(match next {
            Next::Restart => State::Stopping,
            Next::Quit => State::ShuttingDown,
        });
    }

    /// 停止の間に届いて、まだ読んでいない指示の反映
    fn last_request(&self, mut next: Next) -> Next {
        for event in self.receiver.try_iter() {
            next = match event {
                Event::Restart => Next::Restart,
                Event::Quit => Next::Quit,
                Event::Exited => continue,
            };
            self.show_stopping(next);
        }
        next
    }

    /// コマンドの終了か、画面からの指示の待機
    fn wait(&self, process: &Process, deadline: Option<Instant>) -> Waited {
        loop {
            if let Some(&code) = process.exit_code.get() {
                return Waited::Exited(code);
            }
            let event = match deadline {
                None => self.receiver.recv().expect("送信側を自分でも持つ"),
                Some(deadline) => {
                    match self
                        .receiver
                        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    {
                        Ok(event) => event,
                        Err(_) => return Waited::TimedOut,
                    }
                }
            };
            match event {
                Event::Exited => {}
                Event::Restart => return Waited::Asked(Next::Restart),
                Event::Quit => return Waited::Asked(Next::Quit),
            }
        }
    }

    /// 画面からの指示の待機
    fn wait_request(&self) -> Next {
        loop {
            match self.receiver.recv().expect("送信側を自分でも持つ") {
                Event::Restart => return Next::Restart,
                Event::Quit => return Next::Quit,
                Event::Exited => {}
            }
        }
    }

    /// サーバーの起動
    fn spawn_start(&self) -> Option<Process> {
        let start = &self.commands.start;
        if self.commands.start_direct {
            self.launch(start, direct(start, &self.dir))
        } else {
            self.launch(start, shell(start))
        }
    }

    /// サーバー以外のコマンドの起動（空なら何もしない）
    fn spawn(&self, command: &str) -> Option<Process> {
        if command.is_empty() {
            return None;
        }
        self.launch(command, shell(command))
    }

    /// 設定に書いたコマンドの表示と起動
    fn launch(&self, text: &str, command: std::process::Command) -> Option<Process> {
        self.say(&format!("> {text}"));
        Process::spawn(command, &self.dir, self.log.clone(), self.sender.clone())
            .inspect_err(|error| self.say(&format!("コマンドを起動できない：{error}")))
            .ok()
    }

    /// 自分からのメッセージの表示
    fn say(&self, text: &str) {
        self.log.push(Line::message(text));
    }
}

/// コマンドプロンプトの 1 行として実行する指定
fn shell(command: &str) -> std::process::Command {
    let mut shell = std::process::Command::new("cmd.exe");
    shell.raw_arg(format!("/d /s /c \"chcp 65001 >nul & {command}\""));
    shell
}

/// コマンドプロンプトを介さずに実行する指定
fn direct(command: &str, dir: &Path) -> std::process::Command {
    let folder = dir.to_string_lossy();
    let command = command.replace("%CD%", &folder).replace("%cd%", &folder);
    let (program, args) = match command.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"'),
        None => command.split_once([' ', '\t']),
    }
    .unwrap_or((&command, ""));
    let mut direct = if program.contains(['\\', '/']) {
        std::process::Command::new(dir.join(program))
    } else {
        std::process::Command::new(program)
    };
    direct.raw_arg(args.trim_start());
    direct
}

/// 起動したコマンド。破棄すると、そこから起動したプロセスも含めて強制終了する。
struct Process {
    exit_code: Arc<OnceLock<u32>>,
    job: Arc<OwnedHandle>,
}

impl Drop for Process {
    fn drop(&mut self) {
        terminate(&self.job);
    }
}

impl Process {
    /// 出力をログへ流す起動
    fn spawn(
        mut command: std::process::Command,
        dir: &Path,
        log: Arc<Log>,
        sender: Sender<Event>,
    ) -> std::io::Result<Self> {
        let job = Arc::new(create_job()?);
        let (reader, writer) = std::io::pipe()?;
        let mut child = command
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(writer.try_clone()?)
            .stderr(writer)
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()?;
        let assigned = unsafe {
            AssignProcessToJobObject(HANDLE(job.as_raw_handle()), HANDLE(child.as_raw_handle()))
        };
        if let Err(error) = assigned {
            let _ = child.kill();
            return Err(error.into());
        }
        let exit_code = Arc::new(OnceLock::new());
        let process = Self {
            exit_code: exit_code.clone(),
            job: job.clone(),
        };
        let output = std::thread::spawn(move || read_all(reader, &log));
        std::thread::spawn(move || {
            let code = child
                .wait()
                .ok()
                .and_then(|status| status.code())
                .unwrap_or(-1);
            terminate(&job);
            let _ = output.join();
            let _ = exit_code.set(code as u32);
            let _ = sender.send(Event::Exited);
        });
        Ok(process)
    }
}

/// ジョブの中に残るプロセスの強制終了
fn terminate(job: &OwnedHandle) {
    let _ = unsafe { TerminateJobObject(HANDLE(job.as_raw_handle()), 1) };
}

/// 出力の終わりまでの読み取り
fn read_all(mut reader: impl Read, log: &Log) {
    let mut stream = log.open();
    let mut buffer = [0; 8192];
    while let Ok(len @ 1..) = reader.read(&mut buffer) {
        stream.feed(&buffer[..len], log);
    }
    stream.finish(log);
}

/// ハンドルを閉じると中のプロセスを終わらせるジョブの作成
fn create_job() -> windows::core::Result<OwnedHandle> {
    unsafe {
        let job = OwnedHandle::from_raw_handle(CreateJobObjectW(None, None)?.0);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            HANDLE(job.as_raw_handle()),
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
        )?;
        Ok(job)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::mpsc::channel;
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    /// 別のスレッドで動かす試験用のサーバー
    struct Server {
        sender: Sender<Event>,
        log: Arc<Log>,
        seen: Mutex<Vec<String>>,
        thread: JoinHandle<()>,
    }

    impl Server {
        /// 起動
        fn start(commands: &str) -> Self {
            Self::start_with_reload(commands, commands)
        }

        /// 再起動で読み直す設定を分けた起動
        fn start_with_reload(commands: &str, reloaded: &str) -> Self {
            let commands: Commands = toml::from_str(commands).unwrap();
            let reloaded = reloaded.to_owned();
            let log = Arc::new(Log::new(1000, None, None, || {}));
            let (sender, receiver) = channel();
            let events = (sender.clone(), receiver);
            let shared = log.clone();
            let thread = std::thread::spawn(move || {
                let reload = || toml::from_str(&reloaded).map_err(|_| "読めない設定".into());
                run(
                    commands,
                    std::env::temp_dir(),
                    shared,
                    reload,
                    events,
                    |_| {},
                );
            });
            Self {
                sender,
                log,
                seen: Mutex::default(),
                thread,
            }
        }

        /// 文字列を含む行が指定の数だけ現れるまでの待機
        fn wait(&self, text: &str, count: usize) -> bool {
            let limit = Instant::now() + Duration::from_secs(10);
            while Instant::now() < limit {
                let mut seen = self.seen.lock().unwrap();
                let lines = self.log.take().lines.into_iter().map(|line| line.text);
                seen.extend(lines.filter(|text| !text.starts_with("> ")));
                if seen.iter().filter(|line| line.contains(text)).count() >= count {
                    return true;
                }
                drop(seen);
                std::thread::sleep(Duration::from_millis(20));
            }
            false
        }

        /// 終了と、かかった時間
        fn quit(self) -> Duration {
            let start = Instant::now();
            self.sender.send(Event::Quit).unwrap();
            self.thread.join().unwrap();
            start.elapsed()
        }
    }

    const FOREVER: &str = "ping -n 1000 127.0.0.1 >nul";

    #[test]
    fn run_1_準備してから起動し標準エラーも読む() {
        let server = Server::start(&format!(
            "before = 'echo first'\nstart = 'echo second& echo third>&2& {FOREVER}'"
        ));
        assert!(server.wait("third", 1));
        let seen = server.seen.lock().unwrap().join("|");
        assert!(seen.find("first") < seen.find("second"), "{seen}");
        server.quit();
    }

    #[test]
    fn run_2_準備が失敗しても続ける() {
        let server = Server::start(&format!(
            "before = 'exit 5'\nstart = 'echo started& {FOREVER}'"
        ));
        assert!(server.wait("終了コード 5", 1));
        assert!(server.wait("started", 1));
        server.quit();
    }

    #[test]
    fn run_3_途中で終わると終了コードを示して指示を待つ() {
        let server = Server::start("start = 'echo bye& exit 7'");
        assert!(server.wait("終了コード 7", 1));
        assert!(!server.thread.is_finished());
        server.sender.send(Event::Restart).unwrap();
        assert!(server.wait("bye", 2));
        server.quit();
    }

    #[test]
    fn run_3_起動できないコマンドの理由を示す() {
        let server = Server::start("start = 'tailpane-no-such-command'");
        assert!(server.wait("tailpane-no-such-command", 1));
        assert!(server.wait("終了コード", 1));
        server.quit();
    }

    #[test]
    fn run_3_終わったコマンドが残した子プロセスを終わらせる() {
        let server = Server::start("start = 'start /b ping -n 1000 127.0.0.1& exit 3'");
        assert!(server.wait("終了コード 3", 1));
        server.quit();
    }

    #[test]
    fn run_11_直接起動ではコマンドプロンプトを介さない() {
        let server = Server::start("start = 'cmd.exe /d /c echo a^^b'\nstart_direct = true");
        assert!(server.wait("a^b", 1));
        server.quit();
    }

    #[test]
    fn run_11_直接起動するコマンドを実行ファイルと引数に分ける() {
        let dir = Path::new(r"D:\my server");
        for (start, program, args) in [
            ("server", "server", ""),
            (
                r#"wslc run -v "%CD%:/work" -v "%cd%:/x" image"#,
                "wslc",
                r#"run -v "D:\my server:/work" -v "D:\my server:/x" image"#,
            ),
            (
                r#""C:\Program Files\a.exe" --name "x y""#,
                r"C:\Program Files\a.exe",
                r#"--name "x y""#,
            ),
            (r".\a.exe -v", r"D:\my server\.\a.exe", "-v"),
            (r"C:\全角　名\a.exe -v", r"C:\全角　名\a.exe", "-v"),
            (r#""%CD%\bin\a.exe" -v"#, r"D:\my server\bin\a.exe", "-v"),
        ] {
            let command = direct(start, dir);
            assert_eq!(command.get_program(), program, "{start}");
            assert_eq!(command.get_args().collect::<Vec<_>>(), [args], "{start}");
        }
    }

    #[test]
    fn run_12_直接起動できない理由を示して指示を待つ() {
        let server = Server::start("start = 'tailpane-no-such-command'\nstart_direct = true");
        assert!(server.wait("コマンドを起動できない", 1));
        assert!(!server.thread.is_finished());
        server.sender.send(Event::Restart).unwrap();
        assert!(server.wait("コマンドを起動できない", 2));
        server.quit();
    }

    #[test]
    fn end_3_直接起動でも停止コマンドがなければ強制終了する() {
        let server = Server::start("start = 'ping -n 1000 127.0.0.1'\nstart_direct = true");
        assert!(server.wait("127.0.0.1", 1));
        assert!(server.quit() < Duration::from_secs(3));
    }

    #[test]
    fn end_1_停止コマンドを実行して終わる() {
        let flag = std::env::temp_dir().join(format!("tailpane-stop-{}", std::process::id()));
        let name = flag.file_name().unwrap().to_str().unwrap();
        let _ = std::fs::remove_file(&flag);
        let server = Server::start(&format!(
            "start = 'echo up& for /l %i in (0,0,1) do @(if exist {name} (exit 0) else (ping -n 2 127.0.0.1 >nul))'\n\
             stop = 'echo x>{name}'"
        ));
        assert!(server.wait("up", 1));
        let took = server.quit();
        assert!(std::fs::remove_file(&flag).is_ok());
        assert!(took < Duration::from_secs(10), "{took:?}");
    }

    #[test]
    fn end_2_時間内に止まらなければ強制終了する() {
        let server = Server::start(&format!(
            "start = 'echo up& {FOREVER}'\nstop = 'rem nothing'\nstop_timeout_sec = 1"
        ));
        assert!(server.wait("up", 1));
        let took = server.quit();
        assert!(
            took >= Duration::from_secs(1) && took < Duration::from_secs(5),
            "{took:?}"
        );
    }

    #[test]
    fn end_3_停止コマンドがなければ強制終了する() {
        let server = Server::start(&format!("start = 'echo up& {FOREVER}'"));
        assert!(server.wait("up", 1));
        assert!(server.quit() < Duration::from_secs(3));
    }

    #[test]
    fn end_4_停止中に再起動を求められたら起動し直す() {
        let server = Server::start(&format!(
            "start = 'echo up& {FOREVER}'\nstop = 'ping -n 2 127.0.0.1 >nul'\nstop_timeout_sec = 2"
        ));
        assert!(server.wait("up", 1));
        server.sender.send(Event::Quit).unwrap();
        server.sender.send(Event::Restart).unwrap();
        assert!(server.wait("up", 2));
        server.quit();
    }

    #[test]
    fn end_4_停止中に終了を求められたら起動し直さない() {
        let server = Server::start(&format!(
            "start = 'echo up& {FOREVER}'\nstop = 'ping -n 2 127.0.0.1 >nul'\nstop_timeout_sec = 2"
        ));
        assert!(server.wait("up", 1));
        server.sender.send(Event::Restart).unwrap();
        server.sender.send(Event::Quit).unwrap();
        let limit = Instant::now() + Duration::from_secs(10);
        while !server.thread.is_finished() && Instant::now() < limit {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(server.thread.is_finished());
        assert!(server.log.take().lines.iter().all(|line| line.text != "up"));
    }

    #[test]
    fn run_5_再起動のときにコマンドを読み直す() {
        let start = format!("start = 'echo old& {FOREVER}'");
        let server = Server::start_with_reload(&start, &format!("start = 'echo new& {FOREVER}'"));
        assert!(server.wait("old", 1));
        server.sender.send(Event::Restart).unwrap();
        assert!(server.wait("new", 1));
        server.quit();
    }

    #[test]
    fn run_9_設定を読めなければ前のコマンドで起動し直す() {
        let start = format!("start = 'echo old& {FOREVER}'");
        let server = Server::start_with_reload(&start, "broken");
        assert!(server.wait("old", 1));
        server.sender.send(Event::Restart).unwrap();
        assert!(server.wait("読めない設定", 1));
        assert!(server.wait("old", 2));
        server.quit();
    }

    #[test]
    fn run_4_並行コマンドを再起動のたびに入れ替える() {
        let server = Server::start(&format!(
            "start = 'echo up& {FOREVER}'\nalongside = 'echo side& ping -n 4 127.0.0.1 >nul& echo leaked'"
        ));
        assert!(server.wait("side", 1));
        assert!(server.wait("up", 1));
        server.sender.send(Event::Restart).unwrap();
        assert!(server.wait("side", 2));
        assert!(server.wait("leaked", 1));
        std::thread::sleep(Duration::from_secs(1));
        assert!(server.wait("up", 2));
        let leaked = server
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|line| *line == "leaked")
            .count();
        assert_eq!(leaked, 1);
        server.quit();
    }

    #[test]
    fn run_4_終了のときに並行コマンドを終わらせる() {
        let server = Server::start(&format!(
            "start = 'echo up& {FOREVER}'\nalongside = 'echo side& ping -n 3 127.0.0.1 >nul& echo leaked'"
        ));
        assert!(server.wait("side", 1));
        let log = server.log.clone();
        server.quit();
        std::thread::sleep(Duration::from_secs(3));
        assert!(log.take().lines.iter().all(|line| line.text != "leaked"));
    }
}
