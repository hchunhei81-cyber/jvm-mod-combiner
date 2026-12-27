#!/usr/bin/env python3
"""30-minute soak test monitor and acceptance report generator for jvm-mod-combiner.

Features:
- Pure Python 3 stdlib (no third-party dependencies).
- Parameterized duration (default 1800s), sampling interval, and --dry-run mode.
- Periodically samples the process tree (main, child JVM, overlay) for liveness,
  RSS memory growth curve, and CPU usage.
- Streams and parses stdout/stderr logs for DataBus reconnects, timeouts, Rust
  panics, and Java exceptions.
- Safe cleanup of the entire process group on normal exit, SIGINT, or SIGTERM.
- Writes structured JSON report and raw log under ignored `reports/soak/` by
  default (or a custom directory such as `/tmp`) so the Git tree stays clean.
"""

from __future__ import annotations

import argparse
import dataclasses
import datetime as dt
import json
import os
import pathlib
import re
import shlex
import signal
import subprocess
import sys
import threading
import time
from typing import Dict, List, Optional, Tuple


DEFAULT_COMMAND = ["cargo", "run", "--offline", "--", "--mode", "fusion"]
DEFAULT_DURATION_SEC = 1800
DEFAULT_INTERVAL_SEC = 5.0
DEFAULT_REPORT_DIR = pathlib.Path("reports/soak")

RE_RECONNECT = re.compile(
    r"(?:databus|bus).{0,40}(?:reconnect|re-connect|retry)|reconnect(?:ing|ed)?|断线重连|重连",
    re.IGNORECASE,
)
RE_TIMEOUT = re.compile(r"\b(?:timed?\s*out|timeout)\b|超时", re.IGNORECASE)
RE_PANIC = re.compile(r"thread '.*' panicked at|\bPANIC\b|\bpanic!\b")
RE_EXCEPTION = re.compile(r"\b(?:[A-Za-z0-9_$.]+Exception|OutOfMemoryError|StackOverflowError|AssertionError)\b")


@dataclasses.dataclass
class ProcessInfo:
    pid: int
    ppid: int
    rss_kb: int
    pcpu: float
    comm: str
    role: str


@dataclasses.dataclass
class SamplePoint:
    elapsed_sec: float
    timestamp: str
    alive_count: int
    main_alive: bool
    jvm_count: int
    overlay_count: int
    total_rss_mb: float
    main_rss_mb: float
    jvm_rss_mb: float
    overlay_rss_mb: float
    total_cpu_pct: float


def classify_role(pid: int, root_pid: int, comm: str) -> str:
    if pid == root_pid:
        return "main"
    lower = comm.lower()
    if "java" in lower:
        return "jvm"
    if "overlay" in lower or "window_bridge" in lower:
        return "overlay"
    return "child"


def snapshot_process_tree(root_pid: int) -> List[ProcessInfo]:
    """Return all living processes in the tree rooted at root_pid using `ps`."""
    try:
        proc = subprocess.run(
            ["ps", "-axo", "pid=,ppid=,rss=,pcpu=,comm="],
            capture_output=True,
            text=True,
            timeout=5,
            check=False,
        )
    except Exception:
        return []

    if proc.returncode != 0:
        return []

    all_procs: Dict[int, Tuple[int, int, float, str]] = {}
    children_map: Dict[int, List[int]] = {}
    for raw_line in proc.stdout.splitlines():
        line = raw_line.strip()
        if not line:
            continue
        parts = line.split(None, 4)
        if len(parts) < 5:
            continue
        try:
            pid = int(parts[0])
            ppid = int(parts[1])
            rss_kb = int(parts[2])
            pcpu = float(parts[3])
            comm = parts[4]
        except ValueError:
            continue
        all_procs[pid] = (ppid, rss_kb, pcpu, comm)
        children_map.setdefault(ppid, []).append(pid)

    if root_pid not in all_procs:
        return []

    result: List[ProcessInfo] = []
    stack = [root_pid]
    visited = set()
    while stack:
        cur = stack.pop()
        if cur in visited or cur not in all_procs:
            continue
        visited.add(cur)
        ppid, rss_kb, pcpu, comm = all_procs[cur]
        result.append(
            ProcessInfo(
                pid=cur,
                ppid=ppid,
                rss_kb=rss_kb,
                pcpu=pcpu,
                comm=comm,
                role=classify_role(cur, root_pid, comm),
            )
        )
        stack.extend(children_map.get(cur, []))
    return result


class LogAnalyzer:
    def __init__(self, log_path: pathlib.Path, echo: bool = False) -> None:
        self.log_path = log_path
        self.echo = echo
        self._lock = threading.Lock()
        self._fh = log_path.open("w", encoding="utf-8", errors="replace")
        self.line_count = 0
        self.reconnects = 0
        self.timeouts = 0
        self.panics = 0
        self.exceptions = 0
        self.anomaly_samples: List[Dict[str, str]] = []

    def process_line(self, stream_name: str, line: str) -> None:
        text = line.rstrip("\r\n")
        with self._lock:
            self.line_count += 1
            self._fh.write(f"[{stream_name}] {text}\n")
            self._fh.flush()
            if self.echo:
                print(f"[{stream_name}] {text}", flush=True)

            matched_kind: Optional[str] = None
            if RE_PANIC.search(text):
                self.panics += 1
                matched_kind = "panic"
            if RE_EXCEPTION.search(text):
                self.exceptions += 1
                matched_kind = matched_kind or "exception"
            if RE_TIMEOUT.search(text):
                self.timeouts += 1
                matched_kind = matched_kind or "timeout"
            if RE_RECONNECT.search(text):
                self.reconnects += 1
                matched_kind = matched_kind or "reconnect"

            if matched_kind and len(self.anomaly_samples) < 20:
                self.anomaly_samples.append(
                    {"kind": matched_kind, "stream": stream_name, "line": text[:240]}
                )

    def snapshot_counts(self) -> Dict[str, int]:
        with self._lock:
            return {
                "lines": self.line_count,
                "reconnects": self.reconnects,
                "timeouts": self.timeouts,
                "panics": self.panics,
                "exceptions": self.exceptions,
            }

    def close(self) -> None:
        with self._lock:
            if not self._fh.closed:
                self._fh.close()


def _stream_reader(stream, name: str, analyzer: LogAnalyzer) -> None:
    try:
        for line in iter(stream.readline, ""):
            if not line:
                break
            analyzer.process_line(name, line)
    finally:
        try:
            stream.close()
        except Exception:
            pass


def terminate_process_group(proc: subprocess.Popen, grace_sec: float = 5.0) -> None:
    """Safely terminate the spawned process and all its children in its process group."""
    if proc.poll() is not None:
        return
    try:
        pgid = os.getpgid(proc.pid)
    except ProcessLookupError:
        return

    try:
        os.killpg(pgid, signal.SIGTERM)
    except ProcessLookupError:
        return

    deadline = time.monotonic() + grace_sec
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            return
        time.sleep(0.1)

    try:
        os.killpg(pgid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    try:
        proc.wait(timeout=3.0)
    except subprocess.TimeoutExpired:
        pass


def build_summary(
    samples: List[SamplePoint],
    log_counts: Dict[str, int],
    anomaly_samples: List[Dict[str, str]],
    duration_target: float,
    elapsed_sec: float,
    exit_code: Optional[int],
    interrupted: bool,
    command: List[str],
    args: argparse.Namespace,
    dry_run: bool,
    report_path: pathlib.Path,
    log_path: pathlib.Path,
) -> Dict[str, object]:
    peak_rss_mb = max((s.total_rss_mb for s in samples), default=0.0)
    peak_cpu_pct = max((s.total_cpu_pct for s in samples), default=0.0)
    initial_rss_mb = samples[0].total_rss_mb if samples else 0.0
    final_rss_mb = samples[-1].total_rss_mb if samples else 0.0
    rss_growth_mb = round(final_rss_mb - initial_rss_mb, 2)
    rss_growth_pct = (
        round((rss_growth_mb / initial_rss_mb) * 100.0, 2) if initial_rss_mb > 0 else 0.0
    )

    failures: List[str] = []
    if not dry_run:
        if interrupted:
            failures.append("interrupted by signal")
        if exit_code is not None and not args.allow_early_exit:
            failures.append(f"process exited early with code {exit_code}")
        if exit_code is not None and exit_code != 0:
            failures.append(f"non-zero exit code: {exit_code}")
        if log_counts["panics"] > args.max_panics:
            failures.append(f"panics {log_counts['panics']} > {args.max_panics}")
        if log_counts["exceptions"] > args.max_exceptions:
            failures.append(f"exceptions {log_counts['exceptions']} > {args.max_exceptions}")
        if log_counts["timeouts"] > args.max_timeouts:
            failures.append(f"timeouts {log_counts['timeouts']} > {args.max_timeouts}")
        if log_counts["reconnects"] > args.max_reconnects:
            failures.append(f"reconnects {log_counts['reconnects']} > {args.max_reconnects}")
        if args.max_rss_growth_mb is not None and rss_growth_mb > args.max_rss_growth_mb:
            failures.append(
                f"RSS growth {rss_growth_mb} MB > {args.max_rss_growth_mb} MB"
            )

    verdict = "PASS" if not failures else "FAIL"
    return {
        "verdict": verdict,
        "dry_run": dry_run,
        "command": command,
        "duration_target_sec": duration_target,
        "elapsed_sec": round(elapsed_sec, 2),
        "sample_count": len(samples),
        "exit_code": exit_code,
        "interrupted": interrupted,
        "failures": failures,
        "metrics": {
            "initial_rss_mb": round(initial_rss_mb, 2),
            "final_rss_mb": round(final_rss_mb, 2),
            "peak_rss_mb": round(peak_rss_mb, 2),
            "rss_growth_mb": rss_growth_mb,
            "rss_growth_pct": rss_growth_pct,
            "peak_cpu_pct": round(peak_cpu_pct, 2),
        },
        "log_counts": log_counts,
        "anomaly_samples": anomaly_samples,
        "report_path": str(report_path),
        "log_path": str(log_path),
        "samples": [dataclasses.asdict(s) for s in samples],
    }


def print_summary(summary: Dict[str, object]) -> None:
    metrics = summary["metrics"]
    log_counts = summary["log_counts"]
    print("=== Soak Monitor Summary ===")
    print(f"Verdict:         {summary['verdict']}" + (" (dry-run)" if summary["dry_run"] else ""))
    print(f"Command:         {shlex.join(summary['command'])}")
    print(f"Elapsed:         {summary['elapsed_sec']}s / {summary['duration_target_sec']}s")
    print(f"Samples:         {summary['sample_count']}")
    print(
        f"RSS (MB):        initial={metrics['initial_rss_mb']} "
        f"final={metrics['final_rss_mb']} peak={metrics['peak_rss_mb']} "
        f"growth={metrics['rss_growth_mb']} ({metrics['rss_growth_pct']}%)"
    )
    print(f"Peak CPU (%):    {metrics['peak_cpu_pct']}")
    print(
        f"Log Counts:      lines={log_counts['lines']} reconnects={log_counts['reconnects']} "
        f"timeouts={log_counts['timeouts']} panics={log_counts['panics']} "
        f"exceptions={log_counts['exceptions']}"
    )
    if summary["failures"]:
        print(f"Failures:        {'; '.join(summary['failures'])}")
    print(f"Report JSON:     {summary['report_path']}")
    print(f"Log File:        {summary['log_path']}")


def parse_args(argv: Optional[List[str]] = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Run and monitor jvm-mod-combiner for a 30-minute soak test."
    )
    parser.add_argument(
        "--duration",
        type=float,
        default=DEFAULT_DURATION_SEC,
        help=f"Monitoring duration in seconds (default: {DEFAULT_DURATION_SEC}).",
    )
    parser.add_argument(
        "--interval",
        type=float,
        default=DEFAULT_INTERVAL_SEC,
        help=f"Sampling interval in seconds (default: {DEFAULT_INTERVAL_SEC}).",
    )
    parser.add_argument(
        "--report-dir",
        type=pathlib.Path,
        default=DEFAULT_REPORT_DIR,
        help=f"Directory for JSON report and raw log (default: {DEFAULT_REPORT_DIR}).",
    )
    parser.add_argument(
        "--cmd",
        type=str,
        default=None,
        help="Command string to run (default: 'cargo run --offline -- --mode fusion').",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Validate environment, process sampler, and report output without launching target.",
    )
    parser.add_argument(
        "--echo-logs",
        action="store_true",
        help="Echo target stdout/stderr lines live while recording.",
    )
    parser.add_argument(
        "--allow-early-exit",
        action="store_true",
        help="Do not fail solely because the target exited before --duration.",
    )
    parser.add_argument(
        "--grace-seconds",
        type=float,
        default=5.0,
        help="Grace period between SIGTERM and SIGKILL on cleanup (default: 5.0).",
    )
    parser.add_argument("--max-panics", type=int, default=0)
    parser.add_argument("--max-exceptions", type=int, default=0)
    parser.add_argument("--max-timeouts", type=int, default=5)
    parser.add_argument("--max-reconnects", type=int, default=10)
    parser.add_argument("--max-rss-growth-mb", type=float, default=None)
    parser.add_argument(
        "extra_cmd",
        nargs=argparse.REMAINDER,
        help="Optional command after '--' (overrides --cmd).",
    )
    return parser.parse_args(argv)


def main(argv: Optional[List[str]] = None) -> int:
    args = parse_args(argv)
    if args.duration <= 0 or args.interval <= 0:
        print("Error: --duration and --interval must be positive.", file=sys.stderr)
        return 2

    if args.extra_cmd:
        extra = args.extra_cmd[1:] if args.extra_cmd[0] == "--" else args.extra_cmd
        command = extra if extra else DEFAULT_COMMAND
    elif args.cmd:
        command = shlex.split(args.cmd)
    else:
        command = list(DEFAULT_COMMAND)

    args.report_dir.mkdir(parents=True, exist_ok=True)
    stamp = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    prefix = "soak_dry_run" if args.dry_run else "soak_report"
    report_path = args.report_dir / f"{prefix}_{stamp}.json"
    log_path = args.report_dir / f"{prefix}_{stamp}.log"

    if args.dry_run:
        self_tree = snapshot_process_tree(os.getpid())
        analyzer = LogAnalyzer(log_path, echo=False)
        analyzer.process_line("dry-run", "DataBus connected (dry-run self-check)")
        log_counts = analyzer.snapshot_counts()
        analyzer.close()

        samples: List[SamplePoint] = []
        if self_tree:
            total_rss = sum(p.rss_kb for p in self_tree) / 1024.0
            total_cpu = sum(p.pcpu for p in self_tree)
            samples.append(
                SamplePoint(
                    elapsed_sec=0.0,
                    timestamp=dt.datetime.now(dt.timezone.utc).isoformat(),
                    alive_count=len(self_tree),
                    main_alive=True,
                    jvm_count=sum(1 for p in self_tree if p.role == "jvm"),
                    overlay_count=sum(1 for p in self_tree if p.role == "overlay"),
                    total_rss_mb=round(total_rss, 2),
                    main_rss_mb=round(
                        sum(p.rss_kb for p in self_tree if p.role == "main") / 1024.0, 2
                    ),
                    jvm_rss_mb=round(
                        sum(p.rss_kb for p in self_tree if p.role == "jvm") / 1024.0, 2
                    ),
                    overlay_rss_mb=round(
                        sum(p.rss_kb for p in self_tree if p.role == "overlay") / 1024.0, 2
                    ),
                    total_cpu_pct=round(total_cpu, 2),
                )
            )
        summary = build_summary(
            samples=samples,
            log_counts=log_counts,
            anomaly_samples=analyzer.anomaly_samples,
            duration_target=args.duration,
            elapsed_sec=0.0,
            exit_code=None,
            interrupted=False,
            command=command,
            args=args,
            dry_run=True,
            report_path=report_path,
            log_path=log_path,
        )
        report_path.write_text(json.dumps(summary, indent=2), encoding="utf-8")
        print_summary(summary)
        return 0

    stop_event = threading.Event()
    interrupted = False

    def _handle_signal(signum: int, _frame) -> None:
        nonlocal interrupted
        interrupted = True
        stop_event.set()

    signal.signal(signal.SIGINT, _handle_signal)
    signal.signal(signal.SIGTERM, _handle_signal)

    analyzer = LogAnalyzer(log_path, echo=args.echo_logs)
    proc = subprocess.Popen(
        command,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        bufsize=1,
        start_new_session=True,
    )

    t_out = threading.Thread(target=_stream_reader, args=(proc.stdout, "stdout", analyzer), daemon=True)
    t_err = threading.Thread(target=_stream_reader, args=(proc.stderr, "stderr", analyzer), daemon=True)
    t_out.start()
    t_err.start()

    start = time.monotonic()
    deadline = start + args.duration
    samples: List[SamplePoint] = []
    exit_code: Optional[int] = None

    try:
        while not stop_event.is_set():
            now = time.monotonic()
            elapsed = now - start
            tree = snapshot_process_tree(proc.pid)
            total_rss = sum(p.rss_kb for p in tree) / 1024.0
            main_rss = sum(p.rss_kb for p in tree if p.role == "main") / 1024.0
            jvm_rss = sum(p.rss_kb for p in tree if p.role == "jvm") / 1024.0
            overlay_rss = sum(p.rss_kb for p in tree if p.role == "overlay") / 1024.0
            total_cpu = sum(p.pcpu for p in tree)
            samples.append(
                SamplePoint(
                    elapsed_sec=round(elapsed, 2),
                    timestamp=dt.datetime.now(dt.timezone.utc).isoformat(),
                    alive_count=len(tree),
                    main_alive=any(p.role == "main" for p in tree),
                    jvm_count=sum(1 for p in tree if p.role == "jvm"),
                    overlay_count=sum(1 for p in tree if p.role == "overlay"),
                    total_rss_mb=round(total_rss, 2),
                    main_rss_mb=round(main_rss, 2),
                    jvm_rss_mb=round(jvm_rss, 2),
                    overlay_rss_mb=round(overlay_rss, 2),
                    total_cpu_pct=round(total_cpu, 2),
                )
            )

            exit_code = proc.poll()
            if exit_code is not None:
                break
            if now >= deadline:
                break

            remaining = min(args.interval, max(0.0, deadline - now))
            stop_event.wait(remaining)
    finally:
        terminate_process_group(proc, grace_sec=args.grace_seconds)
        t_out.join(timeout=2.0)
        t_err.join(timeout=2.0)
        log_counts = analyzer.snapshot_counts()
        analyzer.close()

    elapsed_sec = time.monotonic() - start
    summary = build_summary(
        samples=samples,
        log_counts=log_counts,
        anomaly_samples=analyzer.anomaly_samples,
        duration_target=args.duration,
        elapsed_sec=elapsed_sec,
        exit_code=exit_code,
        interrupted=interrupted,
        command=command,
        args=args,
        dry_run=False,
        report_path=report_path,
        log_path=log_path,
    )
    report_path.write_text(json.dumps(summary, indent=2), encoding="utf-8")
    print_summary(summary)
    return 0 if summary["verdict"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
