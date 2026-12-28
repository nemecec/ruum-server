# The leader of one run of run.sh on the build server (card OPS-10, backlog B-78, O-100). Linux only.
#
#   supervise.py <run ID> <pid file> <run file> <runs folder> <sweep script> <command...>
#
# It waits for free memory when BUILDBOX_MIN_FREE_MB is set, checks free disk space, starts the
# command, enforces the output and per-run disk limits (BUILDBOX_MAX_OUTPUT_MB,
# BUILDBOX_MAX_DISK_MB, BUILDBOX_MIN_FREE_DISK_MB), writes the status, and lives until every
# process that the command started has ended. For that it is a "child subreaper" (prctl(2)): a
# process whose parent ends becomes a child of this one, whatever it did to its session, process
# group or environment. So "no child left" means that no descendant is left, and only then does
# the sweep remove what the run made in Docker. While this process lives, the run is alive
# (runid.sh): its name stays taken.
import ctypes
import os
import selectors
import signal
import subprocess
import sys
import time

PR_SET_CHILD_SUBREAPER = 36
GRACE_SECONDS = 1  # for processes that are about to end when the command ends
MIB = 1024 * 1024


def write(path, text):
    # Renamed, so that a reader sees all of it or nothing.
    with open(path + ".new", "w") as f:
        f.write(text + "\n")
    os.rename(path + ".new", path)


def env_int(name, default):
    val = os.environ.get(name, "")
    return int(val) if val.isdigit() else default


def env_float(name, default):
    val = os.environ.get(name, "")
    try:
        return float(val) if val else default
    except ValueError:
        return default


def note(msg):
    sys.stderr.flush()
    write_all(2, (msg + "\n").encode("utf-8", "replace"))


def write_all(fd, data):
    view = memoryview(data)
    while view:
        written = os.write(fd, view)
        view = view[written:]


def mem_available_mb(path):
    """Returns MemAvailable in MiB from /proc/meminfo, or None if unavailable."""
    try:
        with open(path, "r") as f:
            for line in f:
                if line.startswith("MemAvailable:"):
                    parts = line.split()
                    if len(parts) >= 2 and parts[1].isdigit():
                        return int(parts[1]) // 1024
    except OSError:
        return None
    return None


def wait_for_memory(min_free_mb, poll_s, meminfo_path, stopped):
    if min_free_mb <= 0:
        return True
    said = False
    while not stopped:
        avail = mem_available_mb(meminfo_path)
        if avail is None or avail >= min_free_mb:
            if said:
                note(f"buildbox: free memory available ({avail} MiB); starting command")
            return True
        if not said:
            note(
                f"buildbox: waiting for free memory ({avail} MiB available, need {min_free_mb} MiB)"
            )
            said = True
        end = time.monotonic() + poll_s
        while not stopped and time.monotonic() < end:
            time.sleep(min(0.1, max(0.01, end - time.monotonic())))
    return False


def free_disk_mb(paths):
    """Returns the smallest free space in MiB across existing paths, or None."""
    best = None
    seen_devs = set()
    for p in paths:
        if not p or not os.path.exists(p):
            continue
        try:
            dev = os.stat(p).st_dev
            if dev in seen_devs:
                continue
            seen_devs.add(dev)
            st = os.statvfs(p)
            avail = (st.f_bavail * st.f_frsize) // MIB
            if best is None or avail < best:
                best = avail
        except OSError:
            continue
    return best


def tree_disk_bytes(paths):
    """Disk bytes used by files under paths (st_blocks * 512, counting each inode once)."""
    total = 0
    seen = set()
    stack = [p for p in paths if p and os.path.exists(p)]
    while stack:
        cur = stack.pop()
        try:
            with os.scandir(cur) as it:
                for entry in it:
                    try:
                        st = entry.stat(follow_symlinks=False)
                    except OSError:
                        continue
                    if entry.is_dir(follow_symlinks=False):
                        stack.append(entry.path)
                    else:
                        key = (st.st_dev, st.st_ino)
                        if key not in seen:
                            seen.add(key)
                            total += st.st_blocks * 512
        except OSError:
            continue
    return total


def descendants(root_pid):
    """All PIDs whose ancestor chain reaches root_pid, read from /proc without forking."""
    up = {}
    try:
        entries = os.listdir("/proc")
    except OSError:
        return []
    for entry in entries:
        if not entry.isdigit():
            continue
        p = int(entry)
        try:
            with open(f"/proc/{p}/stat", "rb") as f:
                s = f.read()
            idx = s.rfind(b") ")
            if idx < 0:
                continue
            fields = s[idx + 2 :].split()
            if len(fields) >= 2:
                up[p] = int(fields[1])
        except (OSError, ValueError):
            continue
    out = []
    for p in up:
        q = up[p]
        steps = 0
        while q > 1 and q != root_pid and steps < 9999:
            q = up.get(q, 0)
            steps += 1
        if q == root_pid:
            out.append(p)
    return out


def signal_descendants(sig, extra_pid=None):
    me = os.getpid()
    pids = set(descendants(me))
    if extra_pid is not None and extra_pid != me:
        pids.add(extra_pid)
    for p in pids:
        try:
            os.kill(p, sig)
        except OSError:
            pass


def children_left(options=os.WNOHANG):
    """Reaps what has ended; whether a child still runs."""
    try:
        while True:
            if os.waitpid(-1, options)[0] == 0:
                return True
    except ChildProcessError:
        return False


def main(run, pidfile, runfile, runs, sweep, *command):
    if ctypes.CDLL(None, use_errno=True).prctl(PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) != 0:
        sys.exit("buildbox: prctl(PR_SET_CHILD_SUBREAPER) failed; the command does not start")

    # A signal is for the command. It reaches the whole process group, this process too, which
    # stays to write the status.
    stopped = []
    for s in (signal.SIGTERM, signal.SIGINT):
        signal.signal(s, lambda signum, _frame: stopped.append(signum))

    # The run file last: run.sh takes it as "the command starts", and may send a signal then.
    write(pidfile, str(os.getpid()))
    write(runfile, run)

    out = os.path.join(runs, run)
    min_free_mb = env_int("BUILDBOX_MIN_FREE_MB", 4096)
    mem_poll = env_float("BUILDBOX_MEM_POLL", 10.0)
    meminfo_path = os.environ.get("BUILDBOX_MEMINFO", "/proc/meminfo")
    max_output_mb = env_int("BUILDBOX_MAX_OUTPUT_MB", 256)
    max_output_bytes = max_output_mb * MIB
    max_disk_mb = env_int("BUILDBOX_MAX_DISK_MB", 20480)
    max_disk_bytes = max_disk_mb * MIB
    min_free_disk_mb = env_int("BUILDBOX_MIN_FREE_DISK_MB", 10240)
    disk_poll = env_float("BUILDBOX_DISK_POLL", 5.0)
    limit_kill_grace = env_float("BUILDBOX_LIMIT_KILL_GRACE", 5.0)
    disk_paths = [p for p in os.environ.get("BUILDBOX_DISK_PATHS", "").split(":") if p]
    free_check_paths = disk_paths + [runs]

    if not wait_for_memory(min_free_mb, mem_poll, meminfo_path, stopped):
        code = 128 + stopped[0]
        subprocess.run(["bash", sweep, "--run", run])
        write(out + ".status", str(code))
        os.unlink(pidfile)
        return

    if min_free_disk_mb > 0:
        avail_disk = free_disk_mb(free_check_paths)
        if avail_disk is not None and avail_disk < min_free_disk_mb:
            note(
                f"buildbox: free disk space is too low ({avail_disk} MiB free, need {min_free_disk_mb} MiB); not starting command"
            )
            subprocess.run(["bash", sweep, "--run", run])
            write(out + ".status", "125")
            os.unlink(pidfile)
            return

    if stopped:
        code = 128 + stopped[0]
        subprocess.run(["bash", sweep, "--run", run])
        write(out + ".status", str(code))
        os.unlink(pidfile)
        return

    start_disk_bytes = tree_disk_bytes(disk_paths) if max_disk_bytes > 0 else 0

    # Through bash, so that a command that is not found gives 127 and its usual message.
    child = subprocess.Popen(
        ["bash", "-c", '"$@"', "buildbox-run", *command],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env={**os.environ, "BUILDBOX_RUN": run},
    )
    if stopped:  # the signal can have come before the child was there
        child.terminate()

    sel = selectors.DefaultSelector()
    for pipe, target_fd in ((child.stdout, 1), (child.stderr, 2)):
        os.set_blocking(pipe.fileno(), False)
        sel.register(pipe, selectors.EVENT_READ, target_fd)

    written_bytes = 0
    limit_reason = None
    limit_at = None
    last_disk_check = time.monotonic()
    last_free_check = time.monotonic()

    def close_pipes():
        for key in list(sel.get_map().values()):
            sel.unregister(key.fileobj)
            try:
                key.fileobj.close()
            except OSError:
                pass

    def trip_limit(reason):
        nonlocal limit_reason, limit_at
        if limit_reason is not None:
            return
        limit_reason = reason
        limit_at = time.monotonic()
        close_pipes()
        note(f"buildbox: {reason}; stopping the command")
        signal_descendants(signal.SIGTERM, child.pid)

    def drain_pipes(timeout):
        nonlocal written_bytes
        if not sel.get_map():
            if timeout > 0:
                time.sleep(timeout)
            return False
        events = sel.select(timeout)
        if not events:
            return False
        for key, _ in events:
            pipe = key.fileobj
            target_fd = key.data
            try:
                chunk = os.read(pipe.fileno(), 65536)
            except BlockingIOError:
                continue
            except OSError:
                chunk = b""
            if not chunk:
                sel.unregister(pipe)
                try:
                    pipe.close()
                except OSError:
                    pass
                continue
            if max_output_bytes > 0 and written_bytes + len(chunk) > max_output_bytes:
                room = max_output_bytes - written_bytes
                if room > 0:
                    write_all(target_fd, chunk[:room])
                    written_bytes += room
                trip_limit(f"output exceeded limit ({max_output_mb} MiB)")
                return True
            write_all(target_fd, chunk)
            written_bytes += len(chunk)
        return True

    child_status = None
    while child_status is None:
        drain_pipes(0.1)
        now = time.monotonic()
        if limit_reason is None:
            if min_free_disk_mb > 0 and now - last_free_check >= min(1.0, disk_poll):
                last_free_check = now
                avail_disk = free_disk_mb(free_check_paths)
                if avail_disk is not None and avail_disk < min_free_disk_mb:
                    trip_limit(
                        f"free disk space dropped below limit ({avail_disk} MiB free, need {min_free_disk_mb} MiB)"
                    )
            if limit_reason is None and max_disk_bytes > 0 and now - last_disk_check >= disk_poll:
                last_disk_check = now
                grown = tree_disk_bytes(disk_paths) - start_disk_bytes
                if grown > max_disk_bytes:
                    trip_limit(
                        f"disk usage grew by {grown // MIB} MiB (limit {max_disk_mb} MiB)"
                    )
        else:
            if now - limit_at >= limit_kill_grace:
                signal_descendants(signal.SIGKILL, child.pid)
        try:
            while True:
                pid, status = os.waitpid(-1, os.WNOHANG)
                if pid == 0:
                    break
                if pid == child.pid:
                    child_status = status
        except ChildProcessError:
            break

    code = os.waitstatus_to_exitcode(child_status) if child_status is not None else 1
    code = 128 - code if code < 0 else code
    if limit_reason is not None and code == 0:
        code = 125

    if limit_reason is not None:
        # Stop any lingering background descendants so a runaway child cannot keep writing.
        end = time.monotonic() + limit_kill_grace
        while children_left():
            sig = signal.SIGKILL if time.monotonic() >= end else signal.SIGTERM
            signal_descendants(sig)
            time.sleep(0.1)
        left = False
    else:
        # Drain remaining output from the exited command while waiting up to GRACE_SECONDS for
        # short-lived children (and pipe EOF).
        end = time.monotonic() + GRACE_SECONDS
        while True:
            left = children_left()
            if not left and not sel.get_map():
                break
            if time.monotonic() >= end:
                break
            drain_pipes(0.05)
        # If no child is left, finish draining any bytes still buffered in the kernel pipe.
        if not left:
            while sel.get_map() and drain_pipes(0.05):
                pass

    if left:
        note(
            "buildbox: the command left processes running; the name and its containers stay"
            " taken until they end (--kill)"
        )
        write(out + ".status", str(code))
        write(out + ".left", "")  # `follow` does not wait for them
        while children_left():
            drain_pipes(0.1)
            if limit_reason is not None and time.monotonic() - limit_at >= limit_kill_grace:
                signal_descendants(signal.SIGKILL)
    close_pipes()
    sel.close()
    subprocess.run(["bash", sweep, "--run", run])
    if not left:
        write(out + ".status", str(code))
    os.unlink(pidfile)


main(*sys.argv[1:])
