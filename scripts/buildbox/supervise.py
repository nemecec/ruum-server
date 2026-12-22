# The leader of one run of run.sh on the build server (card OPS-10). Linux only.
#
#   supervise.py <run ID> <pid file> <run file> <runs folder> <sweep script> <command...>
#
# It starts the command, writes its status, and lives until every process that the command started
# has ended. For that it is a "child subreaper" (prctl(2)): a process whose parent ends becomes a
# child of this one, whatever it did to its session, process group or environment. So "no child
# left" means that no descendant is left, and only then does the sweep remove what the run made in
# Docker. While this process lives, the run is alive (runid.sh): its name stays taken.
import ctypes
import os
import signal
import subprocess
import sys
import time

PR_SET_CHILD_SUBREAPER = 36
GRACE_SECONDS = 1  # for processes that are about to end when the command ends


def write(path, text):
    # Renamed, so that a reader sees all of it or nothing.
    with open(path + ".new", "w") as f:
        f.write(text + "\n")
    os.rename(path + ".new", path)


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
        signal.signal(s, lambda *_: stopped.append(1))

    # The run file last: run.sh takes it as "the command starts", and may send a signal then.
    write(pidfile, str(os.getpid()))
    write(runfile, run)
    # Through bash, so that a command that is not found gives 127 and its usual message.
    child = subprocess.Popen(
        ["bash", "-c", '"$@"', "buildbox-run", *command], env={**os.environ, "BUILDBOX_RUN": run}
    )
    if stopped:  # the signal can have come before the child was there
        child.terminate()
    while True:
        pid, status = os.wait()
        if pid == child.pid:
            break
    code = os.waitstatus_to_exitcode(status)
    code = 128 - code if code < 0 else code

    out = os.path.join(runs, run)
    end = time.monotonic() + GRACE_SECONDS
    while (left := children_left()) and time.monotonic() < end:
        time.sleep(0.05)
    if left:
        print(
            "buildbox: the command left processes running; the name and its containers stay"
            " taken until they end (--kill)",
            file=sys.stderr,
            flush=True,
        )
        write(out + ".status", str(code))
        write(out + ".left", "")  # `follow` does not wait for them
        children_left(0)
    subprocess.run(["bash", sweep, "--run", run])
    if not left:
        write(out + ".status", str(code))
    os.unlink(pidfile)


main(*sys.argv[1:])
