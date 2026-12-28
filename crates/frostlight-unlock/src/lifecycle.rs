use anyhow::{Context, Result, ensure};
use frostlight_session::connection::{destination, transport};
use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::probe::ConsoleStatus;

pub const CAPABILITY: &str = "frostlight-unlock-lock-events-v1";
const TEARDOWN_BOUND: Duration = Duration::from_secs(5);
const ATTACH_BOUND: Duration = Duration::from_secs(5);

// Native macOS notifications only trigger a fresh console observation.
// The same connection reports completion of Screen Sharing teardown.
const REMOTE_SCRIPT: &str = r####"require 'fiddle'
require 'json'
STDOUT.sync = true

h = Fiddle::Handle.new('/usr/lib/libSystem.B.dylib')
i = Fiddle::TYPE_INT
p = Fiddle::TYPE_VOIDP
reg = Fiddle::Function.new(h['notify_register_file_descriptor'], [p, p, i, p], i)
cancel = Fiddle::Function.new(h['notify_cancel'], [i], i)

names = %w[
  com.apple.sessionagent.screenIsLocked
  com.apple.sessionagent.screenIsUnlocked
  com.apple.screenIsLocked
  com.apple.screenIsUnlocked
  com.apple.sessionagent.shieldWindowIsShowing
  com.apple.sessionagent.shieldWindowRaised
  com.apple.sessionagent.shieldWindowLowered
  com.apple.sessionagent.screenLockUIIsShowing
  com.apple.sessionagent.screenLockUIIsShown
  com.apple.sessionagent.screenLockUIIsHidden
  com.apple.system.sessionagent.sessionstatechanged
  com.apple.fastUserSwitchBegin
  com.apple.fastUserSwitchEnd
  com.apple.sessionDidMoveOffConsole
  com.apple.sessionDidMoveOnConsole
  com.apple.sessionDidLogin
  com.apple.userWillLogOut
  com.apple.system.loginwindow.logoutInitiated
  com.apple.system.loginwindow.loginUIUp
  com.apple.loginwindowAppeared
  com.apple.screensaver.didstart
  com.apple.screensaver.didstop
  com.apple.loginwindow.sleepwake
  com.apple.system.powersources.sleep
  com.apple.system.powersources.wake
  com.apple.system.powersources.displaySleep
  com.apple.system.powersources.displayWake
  com.apple.private.system.sleep
]

def emit(s)
  STDOUT.write(s + "\n")
end

def alive?(pid)
  return false if pid <= 0
  Process.kill(0, pid)
  true
rescue Errno::EPERM
  true
rescue Errno::ESRCH
  false
end

def reap(pid)
  return unless pid
  begin
    Process.kill('KILL', pid)
  rescue Errno::ESRCH
  end
  begin
    Process.waitpid(pid)
  rescue Errno::ECHILD
  end
end

# macOS kqueue reports a child exiting without blocking the watcher loop.
KQUEUE_FN = Fiddle::Function.new(h['kqueue'], [], i)
KEVENT_FN = Fiddle::Function.new(h['kevent'], [i, p, i, p, i, p], i)

def exit_queue(pid)
  kq = KQUEUE_FN.call
  raise "cannot create kqueue: #{Fiddle.last_error}" if kq < 0
  io = IO.for_fd(kq)
  # struct kevent on 64-bit macOS: ident, filter, flags, fflags, data, udata.
  # EVFILT_PROC = -5, EV_ADD | EV_ONESHOT = 0x11, NOTE_EXIT = 0x80000000.
  ev = [pid, -5, 0x11, 0x80000000, 0, 0].pack('Q<s<S<L<q<Q<')
  ptr = Fiddle::Pointer[ev]
  rc = KEVENT_FN.call(kq, ptr, 1, nil, 0, nil)
  if rc < 0
    err = Fiddle.last_error
    io.close
    return nil if err == Errno::ESRCH::Errno
    raise "cannot watch Mac console probe: #{err}"
  end
  io
end

tokens = []
notes = []
log_pid = nil
probe = nil
begin
  names.each do |name|
    fd = Fiddle::Pointer.malloc(4)
    tok = Fiddle::Pointer.malloc(4)
    rc = reg.call(name, fd, 0, tok)
    raise "cannot register #{name}: #{rc}" unless rc == 0
    notes << IO.for_fd(fd[0, 4].unpack1('i'))
    tokens << tok[0, 4].unpack1('i')
  end

  daemon = IO.popen(['/usr/bin/pgrep', '-x', 'screensharingd'], &:read).split.map(&:to_i).first || 0
  predicate = '(process == "screensharingd" AND (eventMessage == "reached eof" OR eventMessage CONTAINS "closing connection - log authentication info")) OR (process == "ScreensharingAgent" AND (eventMessage CONTAINS "SSAgent_DisconnectAllComplete_rpc" OR eventMessage CONTAINS "daemon gone")) OR (process == "launchd" AND eventMessage CONTAINS "com.apple.screensharing")'
  log_r, log_w = IO.pipe
  log_pid = Process.spawn('/usr/bin/log', 'stream', '--style', 'compact', '--predicate', predicate, out: log_w, err: File::NULL, in: File::NULL)
  log_w.close

  bridge = File.expand_path('~/Applications/frostlight.app/Contents/MacOS/frostlight')
  ready = false
  closing = false
  log_buf = ''.b
  in_buf = ''.b
  requested = 0
  dirty = false
  active_id = 0
  last_state = nil

  start_probe = lambda do
    r, w = IO.pipe
    begin
      pid = Process.spawn(bridge, '--bridge', 'unlock-console', out: w, err: File::NULL, in: File::NULL)
    rescue SystemCallError => e
      r.close
      w.close
      emit("ERROR cannot read Mac console: #{e.message}")
      next
    end
    w.close
    probe = {pid: pid, io: r, buf: ''.b, id: requested, deadline: Process.clock_gettime(Process::CLOCK_MONOTONIC) + 5, obsolete: false}
    dirty = false
  end

  finish_probe = lambda do |ok|
    pr = probe
    probe = nil
    pr[:io].close unless pr[:io].closed?
    unless pr[:reaped]
      if ok
        Process.waitpid(pr[:pid], Process::WNOHANG) rescue nil
      else
        reap(pr[:pid])
      end
    end
    if pr[:obsolete]
      dirty = true
    elsif ok
      begin
        st = JSON.parse(pr[:buf])
        line = JSON.generate(st)
        if pr[:id] != 0 && pr[:id] == requested && active_id != pr[:id]
          active_id = pr[:id]
          emit("STATE #{pr[:id]} #{line}")
        elsif active_id != 0 && line != last_state
          emit("STATE #{active_id} #{line}")
        end
        last_state = line
      rescue JSON::ParserError
        emit('ERROR invalid Mac console state')
      end
    else
      emit('ERROR reading Mac console timed out')
    end
    # A failed initial probe must not suppress later event-driven observations.
    if !pr[:obsolete] && pr[:id] != 0 && active_id == 0
      active_id = pr[:id]
    end
  end

  trap('TERM') { exit 0 }
  trap('HUP') { exit 0 }
  trap('INT') { exit 0 }

  loop do
    if dirty && probe.nil? && ready && requested != 0
      start_probe.call
    end
    readers = [STDIN, log_r] + notes
    readers << probe[:io] if probe
    timeout = probe ? [probe[:deadline] - Process.clock_gettime(Process::CLOCK_MONOTONIC), 0].max : nil
    selected = IO.select(readers, nil, nil, timeout)
    if probe && Process.clock_gettime(Process::CLOCK_MONOTONIC) >= probe[:deadline]
      finish_probe.call(false)
    end
    next unless selected
    ready_ios = selected[0]

    if ready_ios.include?(STDIN)
      data = STDIN.read_nonblock(4096, exception: false)
      break if data.nil?
      if data != :wait_readable
        in_buf << data
        while (idx = in_buf.index("\n"))
          cmd = in_buf.slice!(0..idx).strip
          if cmd =~ /\Aprobe ([0-9]+)\z/
            requested = Regexp.last_match(1).to_i
            probe[:obsolete] = true if probe
            dirty = true
          end
        end
      end
    end

    changed = false
    notes.each do |n|
      next unless ready_ios.include?(n)
      data = n.read_nonblock(4096, exception: false)
      raise 'Mac notification stream closed' if data.nil?
      changed = true if data != :wait_readable
    end
    dirty = true if changed

    if ready_ios.include?(log_r)
      data = log_r.read_nonblock(65536, exception: false)
      break if data.nil?
      if data != :wait_readable
        log_buf << data
        while (idx = log_buf.index("\n"))
          line = log_buf.slice!(0..idx).force_encoding('UTF-8').scrub
          if !ready && line.start_with?('Filtering the log data')
            ready = true
            emit("READY #{daemon}")
          elsif line.include?('screensharingd[') && (line.include?('reached eof') || line.include?('closing connection - log authentication info'))
            pid = line[/screensharingd\[(\d+):/, 1].to_i
            if pid == daemon
              closing = true
              emit('CLOSING')
            end
          elsif line.include?('ScreensharingAgent[') && line.include?('SSAgent_DisconnectAllComplete_rpc')
            # The logs do not identify which viewer caused this completion.
            # Linux only accepts completions after it begins closing its tunnel,
            # or after this daemon reported a closing connection.
            emit('TEARDOWN disconnect') if closing
            closing = false
          elsif (line.include?('launchd[') && line.include?('com.apple.screensharing')) || (line.include?('ScreensharingAgent[') && line.include?('daemon gone')) || (line.include?('launchd[') && daemon > 0 && line =~ /pid\/#{daemon}\b/)
            if daemon > 0 && !alive?(daemon)
              emit('TEARDOWN daemon')
            end
          end
        end
      end
    end

    if probe && ready_ios.include?(probe[:io])
      data = probe[:eof] ? nil : probe[:io].read_nonblock(65536, exception: false)
      if data.nil? || probe[:eof]
        # The output is complete. Wait for process exit through kqueue, still
        # bounded by the probe deadline and without blocking other events.
        exited = false
        begin
          exited = !Process.waitpid(probe[:pid], Process::WNOHANG).nil?
        rescue Errno::ECHILD
          exited = true
        end
        if !exited && !probe[:eof]
          probe[:io].close
          probe[:eof] = true
          queue = exit_queue(probe[:pid])
          if queue
            probe[:io] = queue
            next
          end
          begin
            exited = !Process.waitpid(probe[:pid], Process::WNOHANG).nil?
          rescue Errno::ECHILD
            exited = true
          end
          raise 'cannot observe Mac console probe exit' unless exited
        end
        if exited
          probe[:reaped] = true
          finish_probe.call(true)
        end
      elsif data != :wait_readable
        probe[:buf] << data
      end
    end
  end
ensure
  reap(probe[:pid]) if probe
  reap(log_pid) if log_pid
  tokens.each { |t| cancel.call(t) }
end
"####;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    BeforeAuth,
    Starting,
    Steady,
}

struct State {
    phase: Phase,
    ready: bool,
    watcher_closed: bool,
    watcher_reported: bool,
    teardown: u64,
    observed_close: Option<u64>,
    baseline: Option<u64>,
    channel_closed: bool,
    console: Option<ConsoleStatus>,
    expected: Option<(u64, String)>,
    terminal: Option<String>,
    stop: bool,
    tunnel_pid: Option<u32>,
    tunnel_open: bool,
    deadline: Option<Instant>,
    finished: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            phase: Phase::BeforeAuth,
            ready: false,
            watcher_closed: false,
            watcher_reported: false,
            teardown: 0,
            observed_close: None,
            baseline: None,
            channel_closed: false,
            console: None,
            expected: None,
            terminal: None,
            stop: false,
            tunnel_pid: None,
            tunnel_open: false,
            deadline: None,
            finished: false,
        }
    }
}

#[derive(Default)]
pub struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn line(&self, line: &str) {
        let mut st = self.lock();
        if line == "READY" || line.starts_with("READY ") {
            st.ready = true;
        } else if line == "CLOSING" {
            if st.baseline.is_none() {
                st.observed_close = Some(st.teardown);
            }
        } else if line == "TEARDOWN disconnect" || line == "TEARDOWN daemon" {
            st.teardown += 1;
        } else if let Some(rest) = line.strip_prefix("STATE ") {
            let Some((id, json)) = rest.split_once(' ') else {
                return;
            };
            if id == "1" {
                match serde_json::from_str::<ConsoleStatus>(json) {
                    Ok(status) => {
                        if st.terminal.is_none()
                            && let Some((session_id, user)) = st.expected.as_ref()
                        {
                            st.terminal = end_reason(&status, *session_id, user).map(str::to_owned);
                        }
                        st.console = Some(status);
                    }
                    Err(e) => {
                        eprintln!("Invalid Mac console state: {e}");
                        return;
                    }
                }
            } else {
                return;
            }
        } else if let Some(error) = line.strip_prefix("ERROR ") {
            eprintln!("Mac lock watcher: {error}");
            return;
        } else {
            return;
        }
        self.changed.notify_all();
    }

    fn watcher_ended(&self) {
        self.lock().watcher_closed = true;
        self.changed.notify_all();
    }

    pub fn channel_closed(&self) {
        self.lock().channel_closed = true;
        self.changed.notify_all();
    }

    fn arm_locked(self: &Arc<Self>, st: &mut State) -> Instant {
        if let Some(end) = st.deadline {
            return end;
        }
        let end = Instant::now() + TEARDOWN_BOUND;
        st.deadline = Some(end);
        let shared = Arc::clone(self);
        thread::spawn(move || {
            let mut st = shared.lock();
            while !st.finished {
                let now = Instant::now();
                if now >= end {
                    eprintln!(
                        "Timed out finishing Screen Sharing teardown; exiting unlock service"
                    );
                    // The process exit closes all descriptors. systemd removes
                    // any remaining children in this service's control group.
                    unsafe { libc::_exit(1) };
                }
                st = shared
                    .changed
                    .wait_timeout(st, end - now)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
        });
        end
    }

    fn snapshot(st: &mut State) {
        if st.baseline.is_none() {
            // Screen Sharing logs do not map a viewer to our SSH tunnel.
            // Accept completion only after closing begins. If the Mac closed
            // the channel itself, include completion since that reported close.
            st.baseline = Some(if st.channel_closed {
                st.observed_close.unwrap_or(st.teardown)
            } else {
                st.teardown
            });
        }
    }

    pub fn attach_tunnel(&self, pid: u32) {
        let mut st = self.lock();
        st.tunnel_pid = Some(pid);
        st.tunnel_open = true;
        st.phase = Phase::Starting;
    }

    pub fn before_tunnel_close(self: &Arc<Self>) {
        let mut st = self.lock();
        if st.tunnel_open {
            let end = self.arm_locked(&mut st);
            // Every exit path, including startup errors, subscribes before
            // closing the tunnel whenever the channel is still open.
            if st.baseline.is_none() && !st.channel_closed {
                while !st.ready && !st.watcher_closed {
                    let now = Instant::now();
                    if now >= end {
                        break;
                    }
                    st = self
                        .changed
                        .wait_timeout(st, end - now)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
            }
            Self::snapshot(&mut st);
        }
        // Clear the PID before the owner reaps the child, so a signal cannot
        // kill a reused PID.
        st.tunnel_pid = None;
    }

    pub fn stop_requested(&self) -> bool {
        self.lock().stop
    }

    fn signal(self: &Arc<Self>, sig: i32) {
        let mut st = self.lock();
        if st.phase == Phase::BeforeAuth {
            drop(st);
            unsafe {
                libc::signal(sig, libc::SIG_DFL);
                libc::raise(sig);
                libc::_exit(128 + sig);
            }
        }
        if st.stop {
            return;
        }
        st.stop = true;
        let end = self.arm_locked(&mut st);
        self.changed.notify_all();

        // During startup the main thread may be blocked reading the tunnel.
        // Unblock it after the watcher is subscribed, preserving the counter.
        if st.phase == Phase::Starting && st.tunnel_open {
            while !st.ready && !st.watcher_closed && !st.finished {
                let now = Instant::now();
                if now >= end {
                    break;
                }
                st = self
                    .changed
                    .wait_timeout(st, end - now)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
            if st.phase == Phase::Starting {
                Self::snapshot(&mut st);
                if let Some(pid) = st.tunnel_pid {
                    unsafe {
                        libc::kill(pid as libc::pid_t, libc::SIGTERM);
                    }
                }
            }
        }
    }
}

static SIGNAL_FD: AtomicI32 = AtomicI32::new(-1);
static GLOBAL: OnceLock<Arc<Shared>> = OnceLock::new();

extern "C" fn on_signal(sig: libc::c_int) {
    let fd = SIGNAL_FD.load(Ordering::SeqCst);
    if fd >= 0 {
        let byte = sig as u8;
        unsafe {
            let errno = libc::__errno_location();
            let saved = *errno;
            libc::write(fd, (&byte as *const u8).cast(), 1);
            *errno = saved;
        }
    }
}

fn install_signals(shared: &Arc<Shared>) -> Result<()> {
    ensure!(
        GLOBAL.set(Arc::clone(shared)).is_ok(),
        "unlock signals already installed"
    );
    let (mut read, write) = UnixStream::pair().context("creating unlock signal pipe")?;
    write.set_nonblocking(true)?;
    SIGNAL_FD.store(write.as_raw_fd(), Ordering::SeqCst);
    // The descriptor lives for the remainder of this service process.
    std::mem::forget(write);
    for sig in [libc::SIGTERM, libc::SIGINT] {
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as *const () as usize;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            if libc::sigaction(sig, &action, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error()).context("installing unlock signal handler");
            }
        }
    }
    let sh = Arc::clone(shared);
    thread::spawn(move || {
        use std::io::Read;
        let mut byte = [0u8; 1];
        while read.read_exact(&mut byte).is_ok() {
            sh.signal(byte[0] as i32);
        }
    });
    Ok(())
}

struct Watcher {
    child: Child,
    stdin: Option<ChildStdin>,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        // EOF tells the remote watcher to terminate and reap its children.
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn command() -> String {
    format!(
        "exec /usr/bin/ruby -e {}",
        crate::reconnect::quote(REMOTE_SCRIPT)
    )
}

pub fn end_reason(st: &ConsoleStatus, session_id: u64, user: &str) -> Option<&'static str> {
    if !st.console || st.session_id != session_id || st.user != user {
        Some("Mac console session changed")
    } else if st.locked == Some(true) {
        Some("Mac locked")
    } else {
        // An indeterminate state, such as Secure Input, is not a lock.
        None
    }
}

pub struct Lifecycle {
    pub shared: Arc<Shared>,
    watcher: Option<Watcher>,
}

impl Lifecycle {
    pub fn new() -> Result<Self> {
        let shared = Arc::new(Shared::default());
        install_signals(&shared)?;
        Ok(Self {
            shared,
            watcher: None,
        })
    }

    pub fn start(&mut self, host: &str, tunnel_pid: u32, session_id: u64, user: &str) {
        self.shared.lock().expected = Some((session_id, user.to_owned()));
        self.shared.attach_tunnel(tunnel_pid);
        match Self::spawn(host, &self.shared) {
            Ok(w) => self.watcher = Some(w),
            Err(e) => {
                eprintln!("Mac lock watcher disabled: {e:#}");
                self.shared.watcher_ended();
            }
        }
    }

    fn spawn(host: &str, shared: &Arc<Shared>) -> Result<Watcher> {
        ensure!(destination(host), "invalid SSH destination");
        let mut child = transport(host, None, false)
            .arg(command())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("starting Mac lock watcher")?;
        let stdin = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .context("Mac lock watcher output missing")?;
        let sh = Arc::clone(shared);
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => sh.line(String::from_utf8_lossy(&buf).trim_end()),
                }
            }
            sh.watcher_ended();
        });
        Ok(Watcher { child, stdin })
    }

    /// Request an observation made after the Mac unlocked.
    pub fn activate(&mut self) {
        let sent = self
            .watcher
            .as_mut()
            .and_then(|w| w.stdin.as_mut())
            .is_some_and(|stdin| {
                stdin
                    .write_all(b"probe 1\n")
                    .and_then(|_| stdin.flush())
                    .is_ok()
            });
        let mut st = self.shared.lock();
        if sent {
            let end = Instant::now() + ATTACH_BOUND;
            while st.console.is_none() && !st.watcher_closed && !st.stop {
                let now = Instant::now();
                if now >= end {
                    eprintln!("Mac lock watcher did not report the console state in time");
                    break;
                }
                st = self
                    .shared
                    .changed
                    .wait_timeout(st, end - now)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
        }
        st.phase = Phase::Steady;
        self.shared.changed.notify_all();
    }

    /// Do not report a successful unlock if the Mac locked again or the
    /// service was asked to stop before systemd received READY.
    pub fn check_ready(&self, session_id: u64, user: &str) -> Result<()> {
        let st = self.shared.lock();
        ensure!(!st.stop, "Unlock service stopped before becoming ready");
        ensure!(
            !st.channel_closed,
            "Screen Sharing control channel closed before becoming ready"
        );
        if let Some(reason) = st.terminal.as_ref() {
            anyhow::bail!("{reason} before the unlock service became ready");
        }
        if let Some(status) = st.console.as_ref()
            && let Some(reason) = end_reason(status, session_id, user)
        {
            anyhow::bail!("{reason} before the unlock service became ready");
        }
        Ok(())
    }

    pub fn wait(&self, session_id: u64, user: &str) {
        monitor(&self.shared, session_id, user);
    }

    /// Before closing the tunnel, make sure teardown events are subscribed.
    pub fn prepare_close(&self) {
        let mut st = self.shared.lock();
        if !st.tunnel_open {
            return;
        }
        let end = self.shared.arm_locked(&mut st);
        if st.channel_closed {
            return;
        }
        while !st.ready && !st.watcher_closed {
            let now = Instant::now();
            if now >= end {
                break;
            }
            st = self
                .shared
                .changed
                .wait_timeout(st, end - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        Shared::snapshot(&mut st);
    }
}

fn monitor(shared: &Shared, session_id: u64, user: &str) {
    let mut st = shared.lock();
    loop {
        if st.stop {
            eprintln!("Unlock service stopping");
            return;
        }
        if st.channel_closed {
            eprintln!("Screen Sharing control channel closed");
            return;
        }
        if let Some(reason) = st.terminal.as_ref() {
            eprintln!("{reason}");
            return;
        }
        if let Some(status) = st.console.as_ref()
            && let Some(reason) = end_reason(status, session_id, user)
        {
            eprintln!("{reason}");
            return;
        }
        if st.watcher_closed && !st.watcher_reported {
            st.watcher_reported = true;
            eprintln!(
                "Mac lock watcher stopped; the next launch will stop this service if the Mac is locked"
            );
        }
        st = shared.changed.wait(st).unwrap_or_else(|e| e.into_inner());
    }
}

fn wait_teardown(shared: &Shared) -> Result<()> {
    let mut st = shared.lock();
    let end = st
        .deadline
        .unwrap_or_else(|| Instant::now() + TEARDOWN_BOUND);
    let baseline = st.baseline.unwrap_or(st.teardown);
    loop {
        if st.teardown > baseline {
            return Ok(());
        }
        if st.watcher_closed {
            anyhow::bail!("Mac lock watcher stopped before Screen Sharing teardown completed");
        }
        let now = Instant::now();
        if now >= end {
            anyhow::bail!("timed out waiting for Screen Sharing teardown");
        }
        st = shared
            .changed
            .wait_timeout(st, end - now)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

impl Drop for Lifecycle {
    fn drop(&mut self) {
        // serve declares this guard first, so the tunnel and pointer server
        // have already been dropped when this runs.
        let (open, ready) = {
            let st = self.shared.lock();
            (st.tunnel_open, st.ready)
        };
        if open {
            if ready || self.shared.lock().teardown > 0 {
                match wait_teardown(&self.shared) {
                    Ok(()) => eprintln!("Screen Sharing teardown completed"),
                    Err(e) => eprintln!("{e:#}"),
                }
            } else {
                eprintln!(
                    "Mac lock watcher was not subscribed; Screen Sharing teardown was not observed"
                );
            }
        }
        self.watcher.take();
        let mut st = self.shared.lock();
        st.finished = true;
        st.phase = Phase::BeforeAuth;
        self.shared.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(locked: Option<bool>) -> ConsoleStatus {
        ConsoleStatus {
            console: true,
            user: "alice".into(),
            session_id: 7,
            foreground: true,
            locked,
            lock_confirmed: locked == Some(true),
            lock_flag_present: locked == Some(true),
            secure_login: false,
            displays: Vec::new(),
        }
    }

    #[test]
    fn decisions_use_observed_console_state() {
        assert_eq!(end_reason(&status(Some(false)), 7, "alice"), None);
        assert_eq!(end_reason(&status(None), 7, "alice"), None);
        assert_eq!(
            end_reason(&status(Some(true)), 7, "alice"),
            Some("Mac locked")
        );
        assert_eq!(
            end_reason(&status(Some(false)), 8, "alice"),
            Some("Mac console session changed")
        );
        let mut switched = status(Some(false));
        switched.console = false;
        assert_eq!(
            end_reason(&switched, 7, "alice"),
            Some("Mac console session changed")
        );
    }

    fn finished(shared: &Shared) {
        shared.lock().finished = true;
        shared.changed.notify_all();
    }

    #[test]
    fn teardown_ignores_stale_and_unrelated_events() {
        let sh = Arc::new(Shared::default());
        sh.line("READY 10");
        sh.attach_tunnel(0);
        sh.line("CLOSING");
        sh.line("TEARDOWN disconnect");
        sh.before_tunnel_close();
        sh.line("2026-12-28 launchd[1:1] service spawned: com.apple.screensharing");
        sh.line("TEARDOWN unrelated");
        {
            let mut st = sh.lock();
            assert_eq!(st.baseline, Some(1));
            assert_eq!(st.teardown, 1);
            st.deadline = Some(Instant::now());
        }
        assert!(wait_teardown(&sh).is_err());
        sh.line("CLOSING");
        sh.line("TEARDOWN disconnect");
        assert!(wait_teardown(&sh).is_ok());
        finished(&sh);
    }

    #[test]
    fn completion_before_main_thread_cleanup_is_preserved() {
        let sh = Arc::new(Shared::default());
        sh.line("READY 10");
        sh.attach_tunnel(0);
        sh.before_tunnel_close();
        sh.line("CLOSING");
        sh.line("TEARDOWN disconnect");
        sh.before_tunnel_close();
        assert!(wait_teardown(&sh).is_ok());
        finished(&sh);

        let remote = Arc::new(Shared::default());
        remote.line("READY 11");
        remote.attach_tunnel(0);
        remote.line("CLOSING");
        remote.line("TEARDOWN disconnect");
        remote.channel_closed();
        remote.before_tunnel_close();
        assert!(wait_teardown(&remote).is_ok());
        finished(&remote);
    }

    #[test]
    fn monitor_ends_on_lock_channel_close_or_stop() {
        for event in 0..3 {
            let sh = Arc::new(Shared::default());
            let worker = {
                let sh = Arc::clone(&sh);
                thread::spawn(move || monitor(&sh, 7, "alice"))
            };
            let json = |locked: &str| {
                format!(
                    r#"{{"console":true,"user":"alice","session_id":7,"foreground":true,"locked":{locked},"lock_confirmed":false,"lock_flag_present":false,"secure_login":false,"displays":[]}}"#
                )
            };
            sh.line(&format!("STATE 0 {}", json("true")));
            sh.line(&format!("STATE 1 {}", json("null")));
            assert!(sh.lock().console.as_ref().unwrap().locked.is_none());
            match event {
                0 => sh.line(&format!("STATE 1 {}", json("true"))),
                1 => sh.channel_closed(),
                _ => {
                    sh.lock().stop = true;
                    sh.changed.notify_all();
                }
            }
            worker.join().unwrap();
        }
    }

    #[test]
    fn lock_observation_remains_latched_after_unlock() {
        let sh = Arc::new(Shared::default());
        sh.lock().expected = Some((7, "alice".into()));
        let encode = |locked: bool| {
            format!(
                r#"STATE 1 {{"console":true,"user":"alice","session_id":7,"foreground":true,"locked":{},"lock_confirmed":false,"lock_flag_present":false,"secure_login":false,"displays":[]}}"#,
                locked
            )
        };
        let life = Lifecycle {
            shared: Arc::clone(&sh),
            watcher: None,
        };
        sh.line(&encode(false));
        assert!(life.check_ready(7, "alice").is_ok());
        sh.line(&encode(true));
        sh.line(&encode(false));
        assert!(life.check_ready(7, "alice").is_err());
        monitor(&sh, 7, "alice");
        drop(life);
    }

    #[test]
    fn startup_error_waits_for_subscription_before_closing() {
        let sh = Arc::new(Shared::default());
        sh.attach_tunnel(0);
        let worker = {
            let sh = Arc::clone(&sh);
            thread::spawn(move || sh.before_tunnel_close())
        };
        sh.line("READY 12");
        worker.join().unwrap();
        assert_eq!(sh.lock().baseline, Some(0));
        sh.line("CLOSING");
        sh.line("TEARDOWN disconnect");
        assert!(wait_teardown(&sh).is_ok());
        finished(&sh);
    }

    #[test]
    fn lost_watcher_does_not_block_teardown() {
        let sh = Arc::new(Shared::default());
        sh.watcher_ended();
        assert!(wait_teardown(&sh).is_err());
    }
}
