"""echtpy's hook: logs each error the app raises and each log record it emits, for "echtpy why".

Put "import echtpy_hook" at the app's entry point. Every uncaught error, in the main thread or any
other thread, is then appended to .echtpy-log/errors.jsonl (or $ECHTPY_LOG/errors.jsonl) as one
JSON line, and the traceback still prints as before. KeyboardInterrupt and SystemExit are not app
errors and are not logged. Where the app catches an error itself, call
echtpy_hook.record(*sys.exc_info()) in that handler; do the same in the function a multiprocessing
child runs, since multiprocessing prints a child's error itself and never calls the hook.

Every log record a logging handler emits is appended to logs.jsonl in the same directory, once,
as the app's levels and filters left it: a record they drop is not kept, and print output is not
either. What a formatter changes (a redacting one) is not seen, nor is a custom handler that
overrides handle() without calling the base. One record object is kept once, however often it is
handled. A MemoryHandler or a QueueHandler only passes a record on, and it is kept when the
handlers behind it emit it: a record still in a MemoryHandler's buffer at a crash is not kept.
A QueueHandler passes on a copy. The copy has lost the exception (its text is in the message), it
gets its seq when the listener emits it, which can be after an error that came later, and a
logger with a QueueHandler and a direct handler keeps the record twice. The app's own output
stays as it was, with one exception: where a handler's emit() raises, the traceback shows one
more frame, this hook's. Errors and records carry the launch, the process id and one counter per
process, so the log lines before an error are those of the same launch and process with a
smaller seq. A record that a handler is still emitting while another thread's error is recorded
can fall on either side of that error. A record that crossed a multiprocessing queue carries the
listener's process and counter, not the child's.

Standard library only, Python 3.8 and later. echtpy init copies this file to the
root of the repository; keep it there, since that is how it knows the repo. The import then needs
the root on sys.path: run the app from the root as "python -m package.module" (or a script at the
root), or set PYTHONPATH to the root for an entry script in a subdirectory.
"""
import datetime, functools, itertools, json, linecache, logging, os, subprocess, sys, threading, time, traceback, weakref

ROOT, STARTED, LAUNCH, _seq = os.path.dirname(os.path.realpath(__file__)), time.time(), "launch_" + os.urandom(6).hex(), itertools.count(1)
_local, _kept = threading.local(), {}


def _or(default, f, *a):
    try: return f(*a)
    except Exception: return default  # git not installed, a str() that raises, a log that cannot be written


def _app(default, f, *a):
    # Runs the app's own code, a __str__. A record that code logs exists only because of the hook:
    # _handle neither keeps nor emits it, so it cannot recurse or change the app's output.
    _local.busy = True
    try: return _or(default, f, *a)
    finally: _local.busy = False


# Empty output outside a repo; with --verify -q, also in a repo with no commits yet. git status
# must not take the index lock: a commit running beside the app would fail on it.
_git = lambda *a: _or("", lambda: subprocess.run(["git", "--no-optional-locks", "-C", ROOT, *a], capture_output=True, text=True).stdout.strip())
_sha, _dirty = (lambda: _git("rev-parse", "--verify", "-q", "HEAD") or None), (lambda: bool(_git("status", "--porcelain", "--untracked-files=no")))
# A file that changed (or went) after the app started is not the code that ran; logs run git once per process.
_changed, _version = (lambda rel: _or(STARTED + 1, os.path.getmtime, os.path.join(ROOT, rel)) > STARTED), functools.lru_cache(None)(lambda: (_sha(), _dirty()))


def _place(path):
    # A real module's path is absolute: kept even if the file has gone since, so _changed logs no
    # version for it. A relative name that is not a file ("<string>", "<frozen ...>", logging's
    # "(unknown file)", an empty pathname) is dropped, since relpath would place it inside ROOT. A
    # virtual environment inside the repo is not the app's code.
    p = os.path.relpath(os.path.realpath(path), ROOT).split(os.sep)
    return "/".join(p) if (os.path.isabs(path) or os.path.isfile(path)) and not {"..", ".venv", "venv", "site-packages"} & set(p) else None


# The path inside the repo, or None, also for a path relpath cannot place (another drive, None).
_rel = functools.lru_cache(None)(lambda path: _or(None, _place, path))


def _append(name, entry):
    os.makedirs(log := os.environ.get("ECHTPY_LOG") or os.path.join(ROOT, ".echtpy-log"), exist_ok=True)
    # Unbuffered append: the line goes out in one write, so two processes cannot interleave.
    with open(os.path.join(log, name), "ab", buffering=0) as out: out.write((json.dumps(entry) + "\n").encode())


def _record(exc_type, exc, tb):
    # The line's text lets echtpy check that the number still holds that line at the sha that ran.
    frames = [{"file": rel, "line": f.lineno, "function": f.name, "text": f.line or None} for f in traceback.extract_tb(tb) if (rel := _rel(f.filename))]
    _append("errors.jsonl", {"id": "err_" + os.urandom(5).hex(), "type": exc_type.__name__, "message": _app("<exception str() failed>", str, exc),
             "ts": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="milliseconds"),
             # The seq is taken before git runs, or what other threads log meanwhile would count as before the error.
             "launch": LAUNCH, "pid": os.getpid(), "seq": next(_seq),
             "sha": None if any(_changed(f["file"]) for f in frames) else _sha(), "dirty": _dirty(), "frames": frames})


# Kept where a handler emitted, so the app's levels and filters have had their say. One record
# reaches every handler on its way up, and a MemoryHandler emits it again later: it is kept once,
# known by identity, as an attribute on the record would show in a formatter that prints them all.
# Known by id, with a weak reference that drops the id when the record dies, so an unhashable
# record is kept too and two threads cannot both keep one. A QueueHandler or a MemoryHandler only
# passes the record on, to handlers that keep it, so it is checked before the record counts as kept.
def _log(handler, record, r, before):
    if {"QueueHandler", "BufferingHandler"} & {c.__name__ for c in type(handler).__mro__}: return
    if _kept.setdefault(i := id(record), w := weakref.ref(record, lambda _, i=i, k=_kept: k.pop(i, None))) is not w: return
    # A record a library made is kept too; it names no repo line. The seq is taken before git runs.
    seq, rel, (sha, dirty), m = next(_seq), _rel(r.pathname), _version(), r.__dict__.get("message")
    e = r.exc_info[1] if isinstance(r.exc_info, tuple) and len(r.exc_info) == 3 else None
    # The message emit()'s formatter wrote after filters ran: building it again would run each argument's
    # __str__ twice, while any message cached earlier by a QueueHandler or a filter is ignored.
    _append("logs.jsonl", {"id": "log_" + os.urandom(8).hex(), "ts": datetime.datetime.fromtimestamp(r.created, datetime.timezone.utc).isoformat(timespec="milliseconds"),
             "level": r.levelname, "logger": r.name, "message": m if isinstance(m, str) and before and before[0] is r and m is not before[1] else _app("<log message formatting failed>", r.getMessage),
             "exc": f"{type(e).__name__}: {_app('<exception str() failed>', str, e)}" if isinstance(e, BaseException) else None,
             "file": rel, "line": rel and r.lineno, "function": rel and r.funcName, "text": rel and (linecache.getline(r.pathname, r.lineno).strip() or None),
             "sha": None if rel and _changed(rel) else sha, "dirty": dirty, "launch": LAUNCH, "pid": os.getpid(), "seq": seq})


# Its names are bound now, so a log call during interpreter shutdown cannot raise on a cleared
# global. What _log cannot reach by then, it does not keep.
def _filter(self, record, previous=logging.Filterer.filter, local=_local, LogRecord=logging.LogRecord):
    if rv := previous(self, record): local.before = (r := rv if isinstance(rv, LogRecord) else record, r.__dict__.get("message"))
    return rv


def _handle(self, record, previous=logging.Handler.handle, local=_local, keep=_log, or_=_or, LogRecord=logging.LogRecord):
    if getattr(local, "busy", False): return False
    prev, local.before = getattr(local, "before", None), None
    try:
        # Python 3.12 returns the record a filter put in its place: that one is what the handler emitted.
        if emitted := previous(self, record): or_(None, keep, self, record, emitted if isinstance(emitted, LogRecord) else record, local.before)
        return emitted
    finally: local.before = prev


# logging's report of a record it cannot format prints the call stack from the first frame outside
# the logging package. This frame is named as if inside it, so that report stays exactly as it was.
_or(None, lambda: setattr(_handle, "__code__", _handle.__code__.replace(co_filename=os.path.join(os.path.dirname(logging.__file__), "echtpy_hook.py"))))


# Appends one error, given as sys.exc_info() gives it; only an Exception (not KeyboardInterrupt/SystemExit) is an app error.
record = lambda exc_type, exc, tb, or_=_or, rec=_record: or_(None, rec, exc_type, exc, tb)
_app_error = lambda t, e, tb, record=record: issubclass(t, Exception) and record(t, e, tb)
sys.excepthook, threading.excepthook = (lambda *e, previous=sys.excepthook, app_error=_app_error: (app_error(*e), previous(*e))), (lambda a, previous=threading.excepthook, app_error=_app_error: (app_error(*a[:3]), previous(a)))
logging.Handler.handle, logging.Handler.filter = _handle, _filter
