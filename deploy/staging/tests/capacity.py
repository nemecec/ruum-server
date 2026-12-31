#!/usr/bin/env python3
"""Does a build fit next to the awake apps? (card CAPACITY; tests/capacity.sh makes the input)

Adds up the requests, as the scheduler does, of everything that runs on staging, and answers for every
way to spread the pods over the servers, not for one. The system pods of each server stay on it. All
others may be anywhere. The question for one case: can the pods be spread so that on every server the build
finds too little memory or too little CPU?

For one spread of the apps, and for one reason per server (CPU or memory), the other pods must bring
at least need[i] of that reason to server i. A pod is on one server only, so with any weights w it brings at
most max(w[i] * its request) to the weighted sum. When all pods together bring less than
sum(w[i] * need[i]), no spread blocks every server. That is a proof for "it fits"; "MAY NOT FIT" means that
there is no such proof. A pod that could be split makes the bound a little too strict, never too weak.

Two rules:
- nothing else runs: a build fits wherever the pods and the apps are, also with all apps on one server;
- one of these runs: it fits while no server has more than two of the awake apps. A CronJob; a step of a
  release before its rollout (the migration); one Helm release that rolls out, with all its extra pods at
  once. The CronJobs may run at any time, so they count beside the steps and the rollouts too. The input
  names the rollouts for which that is not proven ("not_beside_cronjobs"): they get a NOTE.
"""
import itertools
import json
import math
import re
import sys

UNIT = {"": 1, "Ki": 2**10, "Mi": 2**20, "Gi": 2**30, "k": 10**3, "M": 10**6, "G": 10**9}
CPU, MEM = 0, 1
APPS_BESIDE_OTHERS = 2  # the most awake apps on one server for the second rule
WEIGHTS = [x / 20 for x in range(1, 161)]


def cpu(q):  # millicores
    q = str(q)
    return float(q[:-1]) if q.endswith("m") else float(q) * 1000


def mem(q):  # MiB
    m = re.fullmatch(r"([0-9.]+)([A-Za-z]*)", str(q))
    if not m or m[2] not in UNIT:
        sys.exit(f"capacity: odd quantity {q!r}")
    return float(m[1]) * UNIT[m[2]] / 2**20


def req(c):
    r = (c.get("resources") or {}).get("requests") or {}
    lim = (c.get("resources") or {}).get("limits") or {}
    # A limit without a request is the request.
    return math.ceil(cpu(r.get("cpu", lim.get("cpu", 0)))), math.ceil(mem(r.get("memory", lim.get("memory", 0))))


def add(*rs):
    return tuple(sum(x) for x in zip((0, 0), *rs))


def pod(spec):
    """The request of a pod: its containers (with sidecars), or its largest init container."""
    side = [c for c in spec.get("initContainers") or [] if c.get("restartPolicy") == "Always"]
    init = [c for c in spec.get("initContainers") or [] if c.get("restartPolicy") != "Always"]
    run = add(*map(req, spec["containers"] + side))
    return tuple(max([run[k]] + [req(c)[k] for c in init]) for k in (CPU, MEM))


def surge(strategy, replicas):
    if (strategy or {}).get("type") == "Recreate":
        return 0
    s = ((strategy or {}).get("rollingUpdate") or {}).get("maxSurge", "25%")
    return math.ceil(replicas * int(s[:-1]) / 100) if str(s).endswith("%") else int(s)


def read(docs):
    """Of one release: requests on every server, pods that can be anywhere, extra pods of a rollout, CronJobs by name."""
    every, free, extra, timed = [], [], [], {}
    for d in docs:
        kind, spec = d.get("kind"), d.get("spec") or {}
        if kind == "Deployment":
            p, n = pod(spec["template"]["spec"]), spec.get("replicas", 1)
            free += [p] * n
            extra += [p] * surge(spec.get("strategy"), n)
        elif kind == "DaemonSet":
            p = pod(spec["template"]["spec"])
            every.append(p)
            u = (spec.get("updateStrategy") or {}).get("rollingUpdate") or {}
            extra += [p] * int(u.get("maxSurge", 0))
        elif kind == "Job":
            extra.append(pod(spec["template"]["spec"]))
        elif kind == "CronJob":
            timed[d["metadata"]["name"]] = pod(spec["jobTemplate"]["spec"]["template"]["spec"])
        elif kind == "Cluster":  # CloudNativePG; its job pods have the same request
            free += [req(spec)] * spec["instances"]
        elif "template" in spec or kind in ("Pod", "StatefulSet", "ReplicaSet"):
            sys.exit(f"capacity: cannot count a {kind}")
    return every, free, extra, timed


def spare(room, app, apps, pods, most):
    """The worst case: how much is missing (MiB, or weighted millicores) before every server is blocked."""
    worst = None
    n = len(room["servers"])
    for spread in itertools.product(range(most + 1), repeat=n):
        if sum(spread) != apps:
            continue
        for why in itertools.product((CPU, MEM), repeat=n):
            need = [max(0, room["block"][k] - a * app[k]) for k, a in zip(why, spread)]
            open_ = [i for i in range(n) if need[i] > 0]
            best = -math.inf
            for lam in WEIGHTS if len(set(why)) == 2 else [1]:
                w = [lam if k == CPU else 1 for k in why]
                bring = sum(max((w[i] * p[why[i]] for i in open_), default=0) for p in pods)
                best = max(best, sum(w[i] * need[i] for i in open_) - bring)
            if worst is None or best < worst[0]:
                worst = (best, spread, ["CPU" if k == CPU else "memory" for k in why])
    return worst


def main(path):
    with open(path, encoding="utf-8") as f:
        d = json.load(f)
    node, build, app = ((cpu(d[k]["cpu"]), mem(d[k]["memory"])) for k in ("node", "build", "app"))
    every = [(cpu(r["cpu"]), mem(r["memory"])) for r in d["system_every"]]
    free = [(cpu(r["cpu"]), mem(r["memory"])) for r in d["system_free"]]
    rollouts, timed = {}, {}
    for name, docs in d["releases"].items():
        e, f_, x, t = read(docs)
        if not e + f_:
            sys.exit(f"capacity: nothing to count in {name}")
        every, free, rollouts[name] = every + e, free + f_, x
        timed.update(t)
    steps = {}
    for name, docs in d["steps"].items():
        e, f_, steps[name], t = read(docs)
        if e or f_ or t or not steps[name]:
            sys.exit(f"capacity: {name} is not a Job")
    fixed = add(*every)
    room = {
        "servers": range(d["servers"]),
        # What the pods that can move must bring to a server so that the build no longer fits there
        # (all requests are whole millicores and MiB).
        "block": [math.floor(node[k] - build[k] - fixed[k]) + 1 for k in (CPU, MEM)],
    }
    total = add(*free)
    print(f"     on every server {fixed[0]:.0f}m and {fixed[1]:.0f} MiB; pods that can be anywhere {total[0]:.0f}m and {total[1]:.0f} MiB;")
    print(f"     {d['apps']} apps of {app[0]:.0f}m and {app[1]:.0f} MiB; a build {build[0]:.0f}m and {build[1]:.0f} MiB; a server {node[0]:.0f}m and {node[1]:.0f} MiB")
    failed = False
    crons, beside = list(timed.values()), f" while {' and '.join(timed)} runs" if timed else ""
    alone = d["not_beside_cronjobs"]
    if set(alone) - set(rollouts):
        sys.exit(f"capacity: no release {alone}")
    # (what, extra pods, most apps on a server, must it be proven)
    cases = [("nothing else runs", [], d["apps"], True)]
    cases += [(f"{n} runs", [p], APPS_BESIDE_OTHERS, True) for n, p in timed.items()]
    cases += [(n + beside, x + crons, APPS_BESIDE_OTHERS, True) for n, x in steps.items()]
    for n, x in rollouts.items():
        if n in alone:
            cases.append((f"{n} rolls out", x, APPS_BESIDE_OTHERS, True))
        if x:
            cases.append((f"{n} rolls out{beside}", x + crons, APPS_BESIDE_OTHERS, n not in alone))
    for what, extra, most, must in cases:
        left, spread, why = spare(room, app, d["apps"], free + extra, most)
        good = left > 0
        failed |= must and not good
        print(
            f"{'ok  ' if good else 'FAIL' if must else 'NOTE'} {what}, at most {most} awake apps on a server: "
            f"{'a build fits on a server' if good else 'A BUILD MAY NOT FIT'}"
            f" (spare {left:.0f}; the tightest: apps {'+'.join(map(str, spread))}, short of {', '.join(why)})"
        )
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
