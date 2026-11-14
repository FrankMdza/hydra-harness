#!/usr/bin/python3
"""Hydra's permission gate, harness spec 7.5.

The shebang is absolute on purpose. `/usr/bin/env python3` resolves through the
child's own PATH, and the child's PATH is inherited: a venv on it, or a Homebrew
Python that has moved, and the gate does not start. On `claude` a hook that fails
to run fails **open** (6.6), so a PATH lookup is the one dependency this script
cannot afford. `/usr/bin/python3` is what macOS ships, it is 3.9.6 on this
machine as of 2026-09-05, and nothing here needs anything newer.

Generated per spawn with the policy compiled in. This file is the template; the
compiler in `src/policy/mod.rs` replaces the `HYDRA_CONFIG` line below with the
run's own policy and writes the result to `~/hydra/spawn/<run-id>/gate`.

**Nothing here reads a policy file.** 7.5 rules that out: anything read at fire
time is a file that may have changed since the previous tool call. The four
providers measured, `claude`, `cursor-agent`, `agy` and `codex`, snapshot their hook config at
process start, but the config is a
pointer and the script is its target, and the target is read fresh on every
invocation. The policy is in this file, and the gate denies writes to this file
under every policy.

Python because the gate needs JSON and path matching, macOS ships it, and the
user's own 418 lines of PreToolUse guards are already Python, so one language
covers both sets. No third-party imports: this runs inside the child's
environment, which is an allowlist that carries no PYTHONPATH.

The response dialect is argv[1] and is never inferred. `claude` ignores a
response in a shape it does not recognise and allows the call, so a script that
guesses wrong is an open door on exactly one provider.
"""

import hashlib
import json
import os
import shlex
import sys

HYDRA_CONFIG = None  # HYDRA_COMPILED_POLICY

DIALECTS = ("claude", "cursor", "agy")


# --------------------------------------------------------------------------
# Answering
# --------------------------------------------------------------------------


def answer_for(dialect, allowed, reason):
    """The decision in the provider's own shape, as a dict."""
    decision = "allow" if allowed else "deny"
    if dialect == "claude":
        return {
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": decision,
                "permissionDecisionReason": reason,
            }
        }
    if dialect == "cursor":
        return {
            "permission": decision,
            "user_message": reason,
            "agent_message": reason,
        }
    if dialect == "agy":
        return {"decision": decision, "reason": reason}
    raise AssertionError("unreachable: dialect checked in main")


def respond(dialect, allowed, reason):
    """Writes the decision in the provider's own shape.

    `cursor` gets Cursor's own shape rather than Claude's nested one. 6.6 notes
    that Cursor accepts Claude's dialect on `preToolUse`, and it does, through a
    translation the bundle applies to that one event and to no other.
    `beforeReadFile`, which this gate also answers on Cursor, gets no
    translation, so the nested shape there would be an invalid response. One
    shape per provider is the rule that survives both events: `permission`
    plus `user_message`, which research 30's rig answered in and Cursor obeyed
    on 2026.09.02-c22c1a3, and which a `beforeReadFile` deny was measured
    obeying on the same build on 2026-09-06. `agent_message` carries the same
    text so the model reads the reason too, which is what `claude` does with
    its own field.

    An explicit allow is emitted rather than silence. On `claude` the two are
    the same thing, because 6.6 measured that a hook is a veto and never a key:
    an allow is still checked against the permission rules and cannot suppress
    another hook's deny. Saying it out loud is what lets a test tell a decision
    from a crash, and a crash on `claude` fails open.
    """
    sys.stdout.write(json.dumps(answer_for(dialect, allowed, reason)))
    sys.stdout.write("\n")


def deny_without_dialect(reason):
    """The one answer that cannot be spoken in the caller's dialect.

    Nothing said who is asking, so the script answers in the two shapes that
    share a line and exits non-zero as well. `claude` reads the JSON; `agy`
    fails closed on a non-zero exit, so the exit code covers it whatever it
    makes of the body; `cursor` sees two objects where it expects one, which is
    an invalid response, and the hook config Hydra writes says `failClosed`, so
    it blocks the call and loses the reason. Unverified against a running
    provider on purpose, and a wrong guess here fails toward a run that cannot
    start.
    """
    sys.stderr.write("hydra gate: {}\n".format(reason))
    respond("claude", False, reason)
    respond("agy", False, reason)
    sys.exit(2)


# --------------------------------------------------------------------------
# Paths
# --------------------------------------------------------------------------


def fold_ascii(text):
    """Lowercase ASCII letters only.

    Python's str.casefold() follows Unicode equivalence, which disagrees with
    Rust's to_lowercase on characters like ß and ﬁ. Harness spec 15.2 asks for
    macOS filesystem case-insensitivity, which is ASCII-only.
    """
    return "".join(c.lower() if c.isascii() else c for c in text)


def resolve(path, cwd):
    """An absolute, symlink-resolved, case-folded path.

    `realpath` rather than `normpath`, because a symlink inside the worktree
    pointing at `~/.claude` is the cheapest way out of a scoped policy, and
    realpath resolves the existing prefix of a path whose tail does not exist
    yet, which is every file a run is about to create.

    Case-folded because 15.2 says so: `write_file(path="bible.md")` on macOS
    writes `BIBLE.md`, and an exact-case membership test misses it.
    """
    return fold_ascii(resolve_shown(path, cwd))


def resolve_shown(path, cwd):
    """`resolve` without the fold, the spelling a refusal prints.

    The gate compares folded and says what it refused in the case the tool
    call gave. A refusal that printed the folded path read to a tester as the
    gate looking at another file (build ticket 242).
    """
    if not os.path.isabs(path):
        path = os.path.join(cwd, path)
    return os.path.realpath(path)


def resolved_pair(path, cwd):
    """(folded, shown, written) for one path: the first is compared, the second
    printed, the third is the path as the tool call spelled it, which a refusal
    quotes beside the resolution (build ticket 320)."""
    shown = resolve_shown(path, cwd)
    return fold_ascii(shown), shown, path


def link_crossed(path, cwd, lands):
    """(link, target) for the first symlink `path` resolves through whose own
    location `lands` rejects and whose target it accepts, or None.

    `lands` takes a folded, resolved path. A refusal uses this to say how a
    path written inside the worktree ended up somewhere else: the skill links
    `inject` makes point into `skills-snapshots/`, and a refusal that named the
    snapshot without the link read as the gate looking at another file (build
    ticket 320). A relative path is walked from the resolved cwd, so the
    `/var` to `/private/var` link macOS puts under every temp directory is
    crossed only by an absolute path, and `lands` rejects it there.

    The link is printed relative to the cwd when the path was relative and the
    link sits under it, which is how the tool call spelled it.
    """
    relative = not os.path.isabs(path)
    base = os.path.realpath(cwd) if relative else os.sep
    current = base
    for name in path.split(os.sep):
        if name in ("", "."):
            continue
        if name == "..":
            current = os.path.dirname(current)
            continue
        step = os.path.join(current, name)
        if os.path.islink(step):
            target = os.path.realpath(step)
            if not lands(fold_ascii(step)) and lands(fold_ascii(target)):
                if relative and inside(step, base):
                    step = os.path.relpath(step, base)
                return step, target
            current = target
        else:
            current = step
    return None


def quoted(token):
    """A token as a refusal prints it: on one line, and cut at 200 characters.

    One line because `codex` shows the reason as a single stderr line, and a
    cap because a shell token can be a whole `python3 -c` program.
    """
    text = one_line(token)
    if len(text) > 200:
        text = text[:200] + "..."
    return "`{}`".format(text)


def one_line(text):
    """`text` with each newline written as `\\n`."""
    return text.replace("\n", "\\n")


def resolution_facts(written, shown, link):
    """The sentence a refusal adds after naming the denied entry: the path as
    the call wrote it, where it resolved, and the link it went through."""
    text = " {} resolves to {}".format(quoted(written), one_line(shown))
    if link is not None:
        text += " through the link {} to {}".format(one_line(link[0]), one_line(link[1]))
    return text + "."


def inside(path, root):
    """True when `path` is `root` or sits under it. Both already resolved."""
    return path == root or path.startswith(root.rstrip(os.sep) + os.sep)


PATCH_HEADERS = (
    "*** Add File: ",
    "*** Update File: ",
    "*** Delete File: ",
    "*** Move to: ",
)


def parse_patch_paths(body, cwd):
    """Every path an `apply_patch` body names in its headers, as resolved pairs."""
    paths = []
    for line in body.splitlines():
        for prefix in PATCH_HEADERS:
            if line.startswith(prefix):
                raw = line[len(prefix) :].strip()
                if raw:
                    paths.append(resolved_pair(raw, cwd))
                break
    return paths


def paths_from_changes(tool_input, cwd):
    """Paths a replayed `file_change` carries in `changes[].path`, as pairs."""
    changes = tool_input.get("changes")
    if not isinstance(changes, list):
        return []
    paths = []
    for change in changes:
        if not isinstance(change, dict):
            continue
        raw = change.get("path")
        if isinstance(raw, str) and raw:
            paths.append(resolved_pair(raw, cwd))
    return paths


def target_paths(tool, tool_input, cwd):
    """Every path a tool call acts on, or an empty list when it names none.

    Each entry is a `resolved_pair`: folded to compare, unfolded to print, and
    the path as the call wrote it.
    """
    patch_tools = HYDRA_CONFIG.get("patch_path_tools", {})
    if tool in patch_tools:
        paths = []
        field = patch_tools[tool]
        raw = tool_input.get(field)
        if isinstance(raw, str) and raw:
            paths.extend(parse_patch_paths(raw, cwd))
        paths.extend(paths_from_changes(tool_input, cwd))
        seen = set()
        out = []
        for pair in paths:
            if pair[0] not in seen:
                seen.add(pair[0])
                out.append(pair)
        return out
    path = target_path(tool, tool_input, cwd)
    if path is None:
        return []
    return [path]


def target_path(tool, tool_input, cwd):
    """The `resolved_pair` a tool call acts on, or None when the table names no field."""
    field = HYDRA_CONFIG["path_fields"].get(tool)
    if field is None:
        return None
    raw = tool_input.get(field)
    if not isinstance(raw, str) or not raw:
        # `Glob` and `Grep` search the caller's cwd when given no path, so that
        # cwd is the path they act on and the scope check applies to it.
        if tool in HYDRA_CONFIG.get("cwd_default_tools", []) and cwd:
            return resolved_pair(".", cwd)
        return None
    return resolved_pair(raw, cwd)


def protected_root(path):
    """The denied path this one falls under, or None. Already resolved.

    7.5's list has two kinds of entry since ticket 40, and this is where they
    meet: a path is protected when it is inside a denied path and inside none of
    the paths this spawn owns. The rule behind it is one sentence, a run writes
    only inside what Hydra created for it, and it is why the per-run parents can
    be denied whole while a run still writes in its own worktree and a `curate`
    pass in its own checkout of the store.

    One function rather than two so the `file_write` check and the shell check
    cannot drift apart. A carve-out that held for `Write` and not for `Bash`
    would be a rule with a redirect-shaped hole in it, which is the hole ticket
    02 found in the first version of the shell check.

    The own list is read with a default because a gate compiled before ticket 40
    does not carry one. A `KeyError` here would exit non-zero with nothing on
    stdout, and 6.6 measured `claude` allowing the call in that case, so the
    missing key has to read as an empty carve-out rather than as a crash.

    Since build ticket 44 there is a third kind of entry, checked first: the
    hook and provider config the run's own binary reads out of the worktree,
    `.cursor/hooks.json` and its siblings. The skill roots are not here; they
    are write-denied in `evaluate` and a shell command may name them. Those sit inside the one directory the
    run owns, so the carve-out would hand them back, and a `standard` run could
    rewrite the file that points at this script. The Rust side names them in
    `protected_worktree_paths`, and the same default covers a gate compiled
    before the key existed.

    **The longest entry that holds the path, not the first**, since build
    ticket 320. The list nests: `hydra_home()` comes before `runs/` and
    `skills-snapshots/`, and on a machine where the checkout is the runtime
    root every refusal under it named `~/hydra`. A run reading its own linked
    skill could not tell that from a sibling's record.
    """
    for protected in HYDRA_CONFIG.get("protected_worktree_paths", []):
        if inside(path, protected):
            return protected
    for own in HYDRA_CONFIG.get("own_write_paths", []):
        if inside(path, own):
            return None
    return longest(p for p in HYDRA_CONFIG["deny_write_paths"] if inside(path, p))


def longest(entries):
    """The longest of `entries`, or None when there are none."""
    return max(entries, key=len, default=None)


def protected_path_named_by(command, cwd):
    """(entry, facts) for the protected path a shell command names, or None.

    `entry` is the longest deny entry that matched, and `facts` the sentence a
    refusal carries after it: the token as the command wrote it, where it
    resolved, and the symlink it crossed, if one (build ticket 320).

    **`shell` carries no path for the gate to read**, so the deny list of 7.5
    cannot be applied to it the way it is applied to `Write`. Without this, a
    policy that grants `shell` grants a write to the policy directory, to the run
    corpus and to the gate script itself, by redirect, under every policy that
    allows shell at all. That last one composes into a full bypass: an emptied
    script exits 0 and prints nothing, and 6.6 measured `claude` failing open on
    a response in a shape it does not recognise.

    So a command that names a denied path it does not own is refused whole,
    reads included. Which token of a command is a redirect target is not
    decidable without running it, and neither is which is an argument to a
    writing binary, so the refusal is coarse in the same direction 7.4's floor
    is coarse. Reading the corpus is what `curate` scopes `file_read` to, and
    that path goes through the file tools, which carry a path the gate can
    check.

    **A path a substitution builds is not caught**, and neither is one assembled
    from a variable. That is the failure mode 7.4 names out loud for the floor:
    silent permission on the spelling nobody wrote down. This is a floor for the
    same reason and with the same limit, and `IMPLEMENTATION.md` says so rather
    than letting a passing test read as coverage.

    **Two passes, since build ticket 56.** The token pass below resolves each
    argument, which is what catches a relative path and a symlink. It sees whole
    tokens only, so a denied path spelled in full inside a larger one walked
    through it: `sh -c 'cat /…/runs/x'` is one token to shlex, and so is
    `python3 -c "open('/…/runs/x','w')"` and `$'/…/runs/x'`. The path is written
    down in full in all three, which is exactly what this function claims to
    refuse, so missing them was a parsing bug rather than the documented limit.
    The raw pass runs first: the command, case-folded, is searched for each
    denied prefix as a substring. It is coarser still, and deliberately: a
    command that merely mentions a denied path in a comment or a string is
    refused, which is the direction 7.5 already chose when it refuses reads.

    **What the raw pass cannot carry**, and the residual that leaves. A denied
    path with one of this spawn's own paths under it is not on the list, because
    `~/hydra/worktrees` is denied while the run's own worktree sits inside it,
    and a substring search has no way to say "this one but not that one". So a
    sibling run's worktree spelled inside a larger token, `sh -c 'cat
    /…/worktrees/<other-run>/x'`, still reaches the token pass and still walks
    through it. The corpus, the store, the snapshots, the spawn directory and
    the per-run config files are covered when the denied prefix appears whole
    and in canonical form. A path split by a quote, assembled by concatenation,
    percent-encoded, or spelled with `..`, `//` or `/./` inside an interpreter
    or nested-shell token is not.
    """
    # The raw pass. `resolve` is not used here because there is nothing to
    # resolve: this looks for a denied path already spelled absolutely, which is
    # how every interpreter and every nested shell spells one. Since build
    # ticket 319 it reads `shell_layout`'s `raw`, the command with its data
    # heredoc bodies cut out: `cat > f <<'EOF'` writes a body, it does not run
    # one. Single quotes stay in, and `shell_layout` says why.
    layout = shell_layout(command)
    raw = layout["raw"]
    lowered = fold_ascii(raw)
    protected = longest(p for p in denied_prefixes() if p in lowered)
    if protected is not None:
        # The word around the match, cut on whitespace. `fold_ascii` keeps
        # every character in place, so an index into `lowered` is one into
        # `raw`.
        at = lowered.index(protected)
        start = max(raw.rfind(c, 0, at) for c in " \t\n") + 1
        ends = [i for i in (raw.find(c, at) for c in " \t\n") if i != -1]
        word = raw[start : min(ends) if ends else len(raw)]
        return protected, " {} spells it out.".format(quoted(word))

    try:
        segments = split_segments(command, layout)
    except ValueError:
        # An unparseable command. The floor refuses it on its own, and guessing
        # at a path inside one would be the evaluation 7.4 rules out.
        return None
    # A body that is not data is read word by word, the way the token pass read
    # it when shlex still folded it into the opening line's argv.
    for doc in layout["bodies"]:
        if not doc["data"]:
            segments.append([w.strip("'\"`") for w in doc["text"].split()])
    for argv in segments:
        prefix, words = shell_command_words(argv)
        # Prefixes still name paths: `env FILE=../runs/x cat f` and
        # `xargs -a ../runs/x cat` must not lose their assignment/option values.
        for token in prefix + words:
            for candidate in path_candidates(token):
                folded, shown, _ = resolved_pair(candidate, cwd)
                protected = protected_root(folded)
                if protected is not None:
                    link = link_crossed(
                        candidate, cwd, lambda p: protected_root(p) is not None
                    )
                    return protected, resolution_facts(token, shown, link)
    return None


def protected_path_named_in(value):
    """The denied path named anywhere inside a tool call's arguments, or None.

    Walks strings, lists and dicts, because an MCP server's arguments are its
    own shape and a path can sit at any depth. The match is the raw pass's: the
    string, case-folded, searched for each denied spelling. Nothing is resolved,
    because there is nothing to resolve. A relative path in an MCP argument
    walks through, which is the same residual the raw shell pass has and is
    written down beside it in `protected_path_named_by`. This pass sees a path
    only as written; `protected_path_resolved_in` resolves the relative ones
    (build ticket 348).
    """
    if isinstance(value, str):
        lowered = fold_ascii(value)
        return longest(p for p in denied_prefixes() if p in lowered)
    if isinstance(value, dict):
        value = value.values()
    if isinstance(value, (list, tuple)) or hasattr(value, "__iter__"):
        for item in value:
            found = protected_path_named_in(item)
            if found is not None:
                return found
    return None


def protected_path_resolved_in(value, cwd):
    """(entry, facts) for the protected path an MCP argument names once resolved, or None.

    The second pass of build ticket 348. `protected_path_named_in` matches a
    denied spelling as written, so `../../runs/x.jsonl` from a run's worktree
    walked through: it names the corpus only after it is resolved against the
    cwd. Each string that looks like a path resolves the way a shell token does,
    `resolved_pair` and `link_crossed` included, and a refusal names where it
    landed.

    Each whitespace-separated word of a string is tried as well as the whole
    string, because a path inside a sentence is still a path. The shell pass
    gets the same effect by splitting its tokens. A string that is not a path,
    such as `runs`, is skipped here and left to the raw pass.
    """
    for text in strings_in(value):
        for written in dict.fromkeys([text, *text.split()]):
            if "/" not in written and not written.startswith((".", "~")):
                continue
            for candidate in path_candidates(written):
                folded, shown, _ = resolved_pair(candidate, cwd)
                protected = protected_root(folded)
                if protected is not None:
                    link = link_crossed(
                        candidate, cwd, lambda p: protected_root(p) is not None
                    )
                    return protected, resolution_facts(written, shown, link)
    return None


def strings_in(value):
    """Every string inside a tool call's arguments, at any depth."""
    if isinstance(value, str):
        yield value
    elif isinstance(value, dict):
        for item in value.values():
            yield from strings_in(item)
    elif isinstance(value, (list, tuple)):
        for item in value:
            yield from strings_in(item)


def denied_prefixes():
    """Every denied path this spawn does not own, resolved and case-folded.

    The own carve-out is applied here rather than after the match, because a run
    naming its own worktree is the ordinary case and must not be refused. The
    per-run config files of build ticket 44 are denied whole and stay on the
    list; the skill roots are not, because a command naming one is how three of
    the four providers read a skill.
    """
    spellings = HYDRA_CONFIG.get("denied_spellings")
    if spellings is not None:
        return spellings
    # A gate compiled before the key existed. One spelling each, resolved, which
    # is what the other checks already use.
    own = HYDRA_CONFIG.get("own_write_paths", [])
    out = list(HYDRA_CONFIG.get("protected_worktree_paths", []))
    for protected in HYDRA_CONFIG["deny_write_paths"]:
        if not any(inside(protected, o) for o in own):
            out.append(protected)
    return out


def path_candidates(token):
    """Every path a single shell token might be, before resolution.

    Three shapes, because one token is not always one path:

    `--output=/x` hides a path behind a flag and `D=/x` is an assignment whose
    value the next segment will use, so the tail after the first `=` is read as
    well as the token itself. That catches the assignment at the point it is
    written down rather than at the point it is used, which is the only one of
    the two that appears in argv at all.

    `~` and `$HOME` are expanded, because the shell expands them and a rule that
    does not is a rule against one spelling. `expandvars` reads the gate's own
    environment, which is the child's, so it resolves exactly the variables the
    child's shell would. A variable the command sets itself stays unexpanded and
    is caught, when it is caught, by the assignment above.
    """
    if not token:
        return
    seen = set()
    for part in (token, token.split("=", 1)[1] if "=" in token else None):
        if not part or part in seen:
            continue
        seen.add(part)
        yield os.path.expandvars(os.path.expanduser(part))


# --------------------------------------------------------------------------
# The pattern floor, harness spec 7.4
# --------------------------------------------------------------------------


FLOOR_TARGETS = ("git", "aws", "slack.com")

# What a quoted heredoc body may be handed to and still be data: a program that
# copies it to a file or to stdout. Build ticket 319.
DATA_CONSUMERS = ("cat", "tee")

# A process substitution carries a body's output somewhere the gate cannot see,
# the same as `$(`.
PROCESS_SUBSTITUTIONS = ("<(", ">(")


def has_substitution(command):
    return any(m in command for m in HYDRA_CONFIG["floor"]["substitution_markers"])


def heredoc_operator(command, i):
    """The heredoc that `<<` at `i` opens, and the index after its delimiter.

    None when there is no delimiter word. `sure` is False when the word holds
    something a shell would expand before comparing, so the gate cannot say
    which line ends the body.
    """
    n = len(command)
    j = i + 2
    strip_tabs = command.startswith("-", j)
    if strip_tabs:
        j += 1
    while j < n and command[j] in " \t":
        j += 1
    word, quoted, sure = [], False, True
    while j < n and command[j] not in " \t\n;&|<>()":
        c = command[j]
        if c == "\\":
            quoted = True
            word.append(command[j + 1 : j + 2])
            j += 2
        elif c in "'\"":
            close = command.find(c, j + 1)
            if close == -1:
                return None, j
            quoted = True
            word.append(command[j + 1 : close])
            j = close + 1
        else:
            if c in "$`":
                sure = False
            word.append(c)
            j += 1
    if not word:
        return None, i + 2
    doc = {
        "delimiter": "".join(word),
        "strip_tabs": strip_tabs,
        "quoted": quoted,
        "sure": sure,
    }
    return doc, j


def first_word(text):
    """The program a simple command runs, past its assignments, or None."""
    lex = shlex.shlex(text, posix=True, punctuation_chars=True)
    lex.whitespace_split = True
    lex.commenters = ""
    try:
        for token in lex:
            name = token.split("=", 1)[0]
            if "=" in token and name.replace("_", "a").isalnum() and not name[0].isdigit():
                continue
            return os.path.basename(token)
    except ValueError:
        return None
    return None


SHELL_RESERVED_WORDS = frozenset((
    "if", "then", "elif", "else", "fi", "for", "while", "until", "do", "done",
    "case", "esac", "{", "}", "!", "time", "function",
))

# Wrapper options whose next word is a value rather than the program. Equals
# forms and attached short values are one token and need no extra consumption.
SHELL_WRAPPERS = {
    "command": (),
    "builtin": (),
    "exec": ("-a",),
    "nohup": (),
    "env": ("-u", "--unset", "-C", "--chdir"),
    "nice": ("-n", "--adjustment"),
    "timeout": ("-s", "--signal", "-k", "--kill-after"),
    "xargs": (
        "-a", "--arg-file", "-d", "--delimiter", "-E", "-I", "-L", "-n",
        "-P", "-s", "--eof", "--replace", "--max-lines", "--max-args",
        "--max-procs", "--max-chars", "--process-slot-var",
    ),
}


def shell_command_words(argv):
    """(prefix, simple command) for the floor and the protected-path pass.

    Build ticket 329. This reads spellings, not shell state: separators have
    already been split, so `do` starts a loop body and `then` an if body. The
    reserved words are skipped only at the head, never in a program's arguments.
    Function names are declarations; their bodies are checked even if never
    called. `shell_hazard` handles expansions/operators for a bounded shell,
    but has no keyword or wrapper list; that list lives only here.

    The prefix is returned too because assignments and wrapper options can name
    protected paths. Neither consumer evaluates the words or reads a script.
    This remains a pattern floor, not a shell grammar or wrapper interpreter.
    """
    i = 0
    while i < len(argv):
        token = argv[i]
        name, equals, _ = token.partition("=")
        if equals and name and name.replace("_", "a").isalnum() and not name[0].isdigit():
            i += 1
            continue
        if argv[i + 1:i + 2] == ["()"]:
            i += 2  # `name()` declares a function without `function`.
            continue
        if token in SHELL_RESERVED_WORDS:
            i += 1
            if token == "function" and i < len(argv):
                i += 1  # the declared name, not an executable
                if argv[i:i + 1] == ["()"]:
                    i += 1
            if token == "time" and argv[i:i + 1] == ["-p"]:
                i += 1
            continue
        wrapper = os.path.basename(token)
        if wrapper not in SHELL_WRAPPERS:
            break
        i += 1
        while i < len(argv):
            option = argv[i]
            if option == "--":
                i += 1
                break
            if not option.startswith("-") or option == "-":
                break
            if wrapper == "command" and option in ("-v", "-V"):
                # These inspect a name rather than execute it.
                i = len(argv)
                break
            i += 2 if option in SHELL_WRAPPERS[wrapper] else 1
        if wrapper == "timeout" and i < len(argv):
            i += 1  # duration, after options and before the program
    i = min(i, len(argv))
    return argv[:i], argv[i:]


def shell_layout(command):
    """Which parts of a shell command are command lines and which are data.

    Build ticket 319. A character walk with the quote state kept, the way
    `shell_hazard` walks, that returns:

    `lines`, the command text split at every newline outside quotes, with
    comments, line continuations and heredoc bodies taken out. `shlex` folds a
    newline into whitespace and never yields it, so before 319 `exit 0`
    newline `git push --force` was one segment whose binary was `exit`, and the
    floor passed it while it refused `exit 0; git push --force`.

    `bodies`, every heredoc body with its span in `command` and whether it is
    data. A body is data when all of these hold: its delimiter is quoted
    (`<<'EOF'`, `<<"EOF"`, `<<\\EOF`), so the shell expands nothing in it; the
    command it feeds is `cat` or `tee`, which copy it rather than run it; its
    line has no pipe, which would hand the copy to something that may run it;
    and the command holds no substitution outside single quotes, which could
    turn the copy into a command word or a path. A quoted body fed to `sh`, to
    `python3` or through `| sh` is code and stays under both passes.

    `expanding`, what the substitution rule reads: the text outside single
    quotes, plus every body that is not data. Single quotes and `$'...'` make
    their contents literal; double quotes and an unquoted delimiter do not.

    `raw`, what the protected-path substring pass reads: the whole command with
    the data bodies cut out. Single quotes are not cut out of `raw`, and that is
    the rule that tells a quoted path argument from a quoted body. `sh -c 'cat
    <root>/runs/x'` hands its quoted word to a shell as code, and the gate cannot
    tell that word from `echo '<root>/runs/x'` without knowing what every
    program does with its arguments. A heredoc body is different because the
    body's consumer is named on the line, and `cat` and `tee` are the only two
    this trusts. So single quotes exempt the substitution rule and not the
    substring pass, and a quoted body is data to both only under the four
    conditions above.

    When the walk is not sure it read the command the way the shell will,
    nothing is data and `expanding` and `raw` are the whole command, which is
    the floor as it stood before 319 with the newline split added. That covers
    `((`, where `<<` may be an arithmetic shift, an unbalanced quote, and a
    delimiter with `$` or a backquote in it. A heredoc the walk does not
    recognise leaves its body lines in `lines`, which refuses more rather than
    less.

    The residual: a body ends on the first line that is exactly its delimiter.
    A shell that ends one elsewhere would run lines the gate read as data. And
    `cat > x.sh <<'EOF'` followed by `sh x.sh` runs a body the gate did not
    read, which is the same as writing `x.sh` with the Write tool, whose
    content the gate has never read either.
    """
    lines, expanding, bodies, pending, current = [], [], [], [], []
    sure, quote, piped, start = True, None, False, 0
    i, n = 0, len(command)
    while i < n:
        c = command[i]
        following = command[i + 1] if i + 1 < n else ""
        if quote in ("'", "$'"):
            current.append(c)
            if quote == "$'" and c == "\\":
                current.append(following)
                i += 2
                continue
            if c == "'":
                quote = None
            i += 1
            continue
        if c == "\\":
            if following == "\n":
                # A line continuation, which the shell removes.
                i += 2
                continue
            current.append(command[i : i + 2])
            expanding.append(command[i : i + 2])
            i += 2
            continue
        if quote == '"':
            current.append(c)
            expanding.append(c)
            if c == '"':
                quote = None
            i += 1
            continue
        if c == "'" or (c == "$" and following == "'"):
            quote = "'" if c == "'" else "$'"
            current.append(quote)
            i += len(quote)
            continue
        if c == "#" and (not current or current[-1][-1:] in " \t;&|()<>"):
            # A comment. The shell drops it, so it leaves `lines`; it stays in
            # `expanding`, which is how coarse the rule was before.
            end = command.find("\n", i)
            end = n if end == -1 else end
            expanding.append(command[i:end])
            i = end
            continue
        if c == "\n":
            lines.append("".join(current))
            expanding.append(c)
            i += 1
            for doc in pending:
                body_start = i
                body_end = n
                while i < n:
                    end = command.find("\n", i)
                    end = n if end == -1 else end
                    line = command[i:end]
                    if (line.lstrip("\t") if doc["strip_tabs"] else line) == doc["delimiter"]:
                        body_end = i
                        i = min(end + 1, n)
                        break
                    i = min(end + 1, n)
                doc["span"] = (body_start, body_end)
                doc["text"] = command[body_start:body_end]
                doc["piped"] = piped
                bodies.append(doc)
            pending, current, piped, start = [], [], False, 0
            continue
        if c == "<" and following == "<":
            if command.startswith("<<<", i):
                current.append("<<<")
                expanding.append("<<<")
                i += 3
                continue
            doc, end = heredoc_operator(command, i)
            if doc is not None:
                sure = sure and doc["sure"]
                doc["consumer"] = first_word("".join(current[start:]))
                pending.append(doc)
            current.append(command[i:end])
            expanding.append(command[i:end])
            i = end
            continue
        if c == "(" and following == "(":
            sure = False
        if c == "|" and following != "|" and not (current and current[-1] == "|"):
            piped = True
        current.append(c)
        expanding.append(c)
        if c in ";&|()":
            start = len(current)
        i += 1
    lines.append("".join(current))
    if quote is not None:
        sure = False

    markers = HYDRA_CONFIG["floor"]["substitution_markers"]
    outside = "".join(expanding)
    marked = any(m in outside for m in tuple(markers) + PROCESS_SUBSTITUTIONS)
    for doc in bodies:
        doc["data"] = (
            sure
            and not marked
            and doc["quoted"]
            and not doc["piped"]
            and doc["consumer"] in DATA_CONSUMERS
        )
    if not sure:
        for doc in bodies:
            lines.extend(doc["text"].split("\n"))
        return {"lines": lines, "bodies": bodies, "expanding": command, "raw": command}

    raw, cut = [], 0
    for doc in bodies:
        if doc["data"]:
            raw.append(command[cut : doc["span"][0]])
            cut = doc["span"][1]
        else:
            outside += "\n" + doc["text"]
    raw.append(command[cut:])
    return {"lines": lines, "bodies": bodies, "expanding": outside, "raw": "".join(raw)}


def split_segments(command, layout=None):
    """The command's argv lists, split on the shell's own operators and on
    every newline `shell_layout` reads as a separator.

    Raises ValueError on an unbalanced quote, which the caller turns into a
    refusal rather than a guess. `#` is not a comment character here because
    `shell_layout` has already taken the comments out, and shlex would read the
    `#` inside `topic#x` as one and drop the words after it.
    """
    if layout is None:
        layout = shell_layout(command)
    operators = {";", "&&", "||", "|", "&", "(", ")"}
    segments = []
    for line in layout["lines"]:
        lex = shlex.shlex(line, posix=True, punctuation_chars=True)
        lex.whitespace_split = True
        lex.commenters = ""
        current = []
        for token in lex:
            if token in operators:
                if current:
                    segments.append(current)
                current = []
            else:
                current.append(token)
        if current:
            segments.append(current)
    return segments


def short_flags(argv):
    """Every character in a `-abc` cluster, so `git clean -fd` reads as -f -d."""
    chars = set()
    for token in argv:
        if token.startswith("-") and not token.startswith("--") and len(token) > 1:
            chars.update(token[1:])
    return chars


def git_options(argv):
    """The options before the subcommand, the subcommand, and what follows it.

    `git -C /elsewhere push --force` hides its subcommand behind an option that
    takes a value, and 7.4 requires each pattern to consume `-C` and
    `--git-dir` before reading it. Both spellings are handled, `-C x` and
    `--git-dir=x`. The options come back as `(flag, value)` pairs, in the order
    git reads them, so a push can see which directory `-C` moved to.
    """
    takes_value = HYDRA_CONFIG["floor"]["git"]["consume_before_subcommand"]
    options = []
    i = 1
    while i < len(argv):
        token = argv[i]
        if token in takes_value:
            value = argv[i + 1] if i + 1 < len(argv) else ""
            options.append((token, value))
            i += 2
            continue
        flag = next((opt for opt in takes_value if token.startswith(opt + "=")), None)
        if flag is not None:
            options.append((flag, token[len(flag) + 1 :]))
            i += 1
            continue
        if token.startswith("-"):
            i += 1
            continue
        return options, token, argv[i + 1 :]
    return options, None, []


def read_text(path):
    try:
        with open(path, encoding="utf-8", errors="replace") as handle:
            return handle.read()
    except OSError:
        return None


def git_dir_at(cwd):
    """The git directory of the checkout at `cwd`, or None when there is none.

    A linked worktree carries a `.git` file that reads `gitdir: <path>`, and a
    plain checkout has a `.git` directory. Git looks in each ancestor for one,
    so this does too.
    """
    here = os.path.abspath(cwd)
    while True:
        dotgit = os.path.join(here, ".git")
        if os.path.isdir(dotgit):
            return dotgit
        if os.path.isfile(dotgit):
            text = read_text(dotgit) or ""
            if not text.startswith("gitdir:"):
                return None
            # `os.path.join` keeps an absolute target as it is.
            return os.path.join(here, text[len("gitdir:") :].strip())
        parent = os.path.dirname(here)
        if parent == here:
            return None
        here = parent


def upstream_merge(git_dir, branch):
    """The `branch.<branch>.merge` in the shared config, `refs/heads/` removed.

    A linked worktree keeps its branch config in the repository it was added
    from, which its `commondir` file names. Only the plain `[branch "name"]`
    section header is read, which is the form git writes.
    """
    common = read_text(os.path.join(git_dir, "commondir"))
    shared = os.path.join(git_dir, common.strip()) if common else git_dir
    text = read_text(os.path.join(shared, "config")) or ""
    wanted = '[branch "{}"]'.format(branch)
    in_section = False
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("["):
            in_section = stripped == wanted
            continue
        key, sep, value = stripped.partition("=")
        if in_section and sep and key.strip().lower() == "merge":
            value = value.strip()
            prefix = "refs/heads/"
            return value[len(prefix) :] if value.startswith(prefix) else value
    return None


def protected_branch(name):
    rules = HYDRA_CONFIG["floor"]["git"]
    if name in rules["protected_branches"]:
        return True
    return any(name.startswith(prefix) for prefix in rules["protected_branch_prefixes"])


def bare_push_violation(git_dir):
    """What a `git push` with no refspec would send, when that is protected.

    Git sends the branch HEAD names, and a remote receives the name the upstream's
    `merge` holds. Both are judged, so a bare push from a checkout of `master` is
    refused the way `git push origin master` is. A detached HEAD names no branch
    and is left alone.
    """
    if git_dir is None:
        return None
    prefix = "ref: refs/heads/"
    head = read_text(os.path.join(git_dir, "HEAD")) or ""
    if not head.startswith(prefix):
        return None
    name = head[len(prefix) :].strip()
    if protected_branch(name):
        return "git push with no refspec from the protected branch {}".format(name)
    target = upstream_merge(git_dir, name)
    if target and protected_branch(target):
        return "git push with no refspec to the protected branch {}, the upstream of {}".format(
            target, name
        )
    return None


def repo_config_texts(git_dir):
    """The text of each repository config a push reads, the shared one included.

    A linked worktree keeps the shared `config` in the repository its `commondir`
    file names, so that file is read beside the worktree's own.
    """
    texts = [read_text(os.path.join(git_dir, "config")) or ""]
    common = read_text(os.path.join(git_dir, "commondir"))
    if common:
        texts.append(read_text(os.path.join(git_dir, common.strip(), "config")) or "")
    return texts


def join_config_continuations(text):
    """Join git config lines that end with a backslash."""
    out, buf = [], []
    for line in text.splitlines():
        if line.endswith("\\"):
            buf.append(line[:-1])
            continue
        buf.append(line)
        out.append("".join(buf))
        buf = []
    if buf:
        out.append("".join(buf))
    return "\n".join(out)


def split_config_header(stripped):
    """`([header], rest)` for a line that opens a section, or None if `]` is missing."""
    if not stripped.startswith("["):
        return None
    quoted = False
    for i, char in enumerate(stripped):
        if char == '"':
            quoted = not quoted
        elif char == "]" and not quoted:
            return stripped[: i + 1], stripped[i + 1 :]
    return None


def config_section(header):
    """`(name, subsection)` for a `[name "subsection"]` header, or None.

    The name is lowercased, since git ignores its case. A quoted subsection is
    kept as written, since git reads it as case-sensitive. A dotted `[name.sub]`
    lowercases the whole form. A plain `[name]` has `""`.
    """
    body = header.strip()
    if not body.startswith("[") or not body.endswith("]"):
        return None
    inner = body[1:-1].strip()
    if not inner:
        return None
    if '"' in inner or " " in inner:
        name, _, sub = inner.partition(" ")
        return name.lower(), sub.strip().strip('"')
    name, _, sub = inner.partition(".")
    return name.lower(), sub.lower()


def config_value(raw):
    """A config value as git reads it: quotes dropped, and `#` or `;` outside quotes ends it."""
    out = []
    quoted = False
    for char in raw:
        if char == '"':
            quoted = not quoted
        elif char in "#;" and not quoted:
            break
        else:
            out.append(char)
    return "".join(out).strip()


def config_push_violation(git_dir, remote_name=None):
    """Why repository config makes a bare push, or one to `remote_name`, unsafe.

    With no refspec on the command line, git takes `push.default` and
    `remote.<name>.push` from the repository config. `matching` pushes every shared
    branch, and each `remote.<name>.push` value is a refspec git sends. With no
    remote named, every remote is judged, which is the safe side of a floor.
    """
    # The scanner is not git's parser, so a shape it does not understand refuses.
    for text in repo_config_texts(git_dir):
        section = None
        for line in join_config_continuations(text).splitlines():
            stripped = line.strip()
            if not stripped or stripped[0] in "#;":
                continue
            if stripped.startswith("["):
                parts = split_config_header(stripped)
                if parts is None:
                    return "git push with config the gate cannot parse"
                header, rest = parts
                section = config_section(header)
                if section is None:
                    return "git push with config the gate cannot parse"
                if section[0] in ("include", "includeif"):
                    return "git push with include in config, which the gate does not read"
                stripped = rest.strip()
                if not stripped or stripped[0] in "#;":
                    continue
            if section is None:
                continue
            name, sub = section
            key, sep, raw = stripped.partition("=")
            if not sep:
                continue
            key = key.strip().lower()
            value = config_value(raw)
            if name == "push" and key == "default" and value.lower() == "matching":
                return "git push with push.default=matching in config, which pushes every shared branch"
            if name == "remote" and key == "push" and remote_name in (None, sub):
                reason = push_refspec_violation(value, [git_dir])
                if reason:
                    return reason
    return None


def push_git_dirs(options, cwd):
    """The git directories a push may read its branch from.

    `-C` moves the search for `.git`, and `--git-dir` names the directory
    outright. Options are applied in the order git reads them. Git does not
    search a `--work-tree` for `.git`, but its checkout is checked as well. The
    extra check can refuse a push git would have allowed, which is the safe side
    of a floor.
    """
    base = os.path.abspath(cwd)
    git_dir = None
    work_tree = None
    for flag, value in options:
        if flag == "-C":
            base = os.path.join(base, value)
        elif flag == "--git-dir":
            git_dir = os.path.join(base, value)
        elif flag == "--work-tree":
            work_tree = os.path.join(base, value)
    if git_dir is not None:
        return [git_dir]
    found = [git_dir_at(base)]
    if work_tree is not None:
        found.append(git_dir_at(work_tree))
    return [found_dir for found_dir in found if found_dir is not None]


def push_refspec_violation(token, git_dirs):
    """Why one refspec, or a `remote.<name>.push` value, may not be pushed.

    A `HEAD` or `@` target names the checkout's own branch, so it is judged the
    way a bare push is. A `refs/heads/` prefix is stripped before the protected
    lists are read, and other `refs/` spellings keep their last component. A
    target containing `*` is refused. An empty `:` is refused, because git then
    pushes every matching branch.
    """
    rules = HYDRA_CONFIG["floor"]["git"]
    if token.startswith("+"):
        return "git push with a forced refspec, {}".format(token)
    source, colon, target = token.rpartition(":")
    if colon and not source and not target:
        return "git push with an empty refspec, which pushes every matching branch"
    if not colon:
        target = token
    if "*" in target:
        return "git push with a wildcard refspec, {}".format(token)
    if target in ("HEAD", "@"):
        for git_dir in git_dirs:
            reason = bare_push_violation(git_dir)
            if reason:
                return reason
        return None
    if target.startswith("refs/heads/"):
        target = target[len("refs/heads/") :]
    elif target.startswith("refs/"):
        target = target.rsplit("/", 1)[-1]
    if target in rules["protected_branches"]:
        return "git push to the protected branch {}".format(target)
    if protected_branch(target):
        return "git push to a protected branch, {}".format(token)
    return None


UNREAD_GIT_CONFIG = frozenset((
    "GIT_CONFIG",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
))


def git_config_assignment(token):
    """The GIT_CONFIG* name a leading assignment sets, or None."""
    name, eq, _ = token.partition("=")
    if not eq:
        return None
    if name in UNREAD_GIT_CONFIG:
        return name
    prefix = "GIT_CONFIG_KEY_"
    if name.startswith(prefix) and name[len(prefix) :].isdigit():
        return name
    return None


def check_git(argv, cwd, prefix=()):
    rules = HYDRA_CONFIG["floor"]["git"]
    options, sub, rest = git_options(argv)
    if sub is None:
        return None

    if sub == "push":
        for flag in rules["push_forbidden_flags"]:
            if flag in rest:
                return "git push {}".format(flag)
        # `--config-env` names a variable the gate does not read, so it is refused.
        if any(flag == "--config-env" for flag, _ in options):
            return "git push with --config-env, which the gate does not read"
        for token in prefix:
            name = git_config_assignment(token)
            if name:
                return "git push with {}, which the gate does not read".format(name)
        git_dirs = push_git_dirs(options, cwd)
        for flag, value in options:
            if flag != "-c":
                continue
            key, _, setting = value.partition("=")
            key = key.lower()
            if key == "include.path" or (
                key.startswith("includeif.") and key.endswith(".path")
            ):
                return "git push with -c include, which the gate does not read"
            if key == "push.default" and setting.lower() == "matching":
                return "git push with push.default=matching, which pushes every shared branch"
            if key.startswith("remote.") and key.endswith(".push"):
                reason = push_refspec_violation(setting, git_dirs)
                if reason:
                    return reason
        positional = [t for t in rest if not t.startswith("-")]
        if len(positional) < 2:
            # No refspec: the branch git sends is the one the checkout names, and
            # the repository config may name another through `push.default` or
            # `remote.<name>.push`.
            remote_name = positional[0] if len(positional) == 1 else None
            for git_dir in git_dirs:
                reason = bare_push_violation(git_dir) or config_push_violation(
                    git_dir, remote_name
                )
                if reason:
                    return reason
            return None
        for token in positional[1:]:
            reason = push_refspec_violation(token, git_dirs)
            if reason:
                return reason
        return None

    if sub == "clean":
        flags = short_flags(rest)
        forced = "f" in flags or "--force" in rest
        wanted = {c.lstrip("-") for c in rules["clean_requires_force_with"]}
        if forced and (flags & wanted):
            return "git clean -f with -d or -x"
        return None

    if sub == "worktree" and rest[:1] == ["list"]:
        # 7.4 forbids `git worktree` in every form but this one, and a forbidden
        # entry is an argv prefix that cannot say "except", so the exception is
        # here beside `clean`'s. Listing worktrees reads; `remove --force`
        # discards a sibling run's uncommitted work and `prune` drops the
        # registration `hydra reap` needs. Bare `git worktree` names no form and
        # falls through to the forbidden entry below.
        return None

    if sub == "symbolic-ref":
        positional = [t for t in rest if not t.startswith("-")]
        if len(positional) >= 2:
            return "git symbolic-ref in write form"
        return None

    for entry in rules["forbidden"]:
        head = entry["argv"]
        if sub != head[0]:
            continue
        if len(head) == 1:
            return "git {}, {}".format(sub, entry["why"])
        if head[1] in rest:
            return "git {} {}, {}".format(sub, head[1], entry["why"])
    return None


def check_aws(argv):
    rules = HYDRA_CONFIG["floor"]["aws"]
    positional = [t for t in argv[1:] if not t.startswith("-")]
    if not positional:
        return None
    sub = positional[0]
    for forbidden in rules["forbidden_subcommands"]:
        if sub == forbidden[0]:
            return "aws {}".format(sub)
    if sub == "s3" and len(positional) > 1:
        if positional[1] in rules["s3_forbidden_operations"]:
            return "aws s3 {}".format(positional[1])
    return None


def check_slack(command):
    rules = HYDRA_CONFIG["floor"]["slack"]
    lowered = fold_ascii(command)
    for host in rules["forbidden_hosts"]:
        if host in lowered:
            return "a {} URL".format(host)
    for method in rules["forbidden_methods"]:
        if method in lowered:
            return "the Slack method {}".format(method)
    for prefix in rules["forbidden_method_prefixes"]:
        if "slack.com" in lowered and prefix in lowered:
            return "a Slack {}* method".format(prefix)
    return None


def floor_violation(command, cwd):
    """What the floor refuses in this shell command, or None.

    A floor and never a gate. It catches the spellings compiled into this
    script and nothing else, which is the failure mode 7.4 names out loud
    rather than hides. `cwd` is the directory the command runs in, which is
    where a bare `git push` finds the branch it would send.
    """
    layout = shell_layout(command)
    if has_substitution(layout["expanding"]):
        # 7.4: refuse a subcommand arriving from a substitution rather than
        # trying to evaluate it. Which segment the substitution feeds is not
        # decidable without running it, so the refusal covers the command when
        # any floor target is named anywhere in it. Since build ticket 319 a
        # marker inside single quotes or inside a data body is not a
        # substitution, because the shell does not expand it there; the target
        # is still searched for in the whole command, data included, because
        # `$(echo 'git') push` reads its word out of single quotes.
        lowered = fold_ascii(command)
        if any(target in lowered for target in FLOOR_TARGETS):
            return "a shell substitution in a command naming git, aws or Slack"
        return None

    try:
        segments = split_segments(command, layout)
    except ValueError:
        return "a command the floor could not parse"

    hit = check_slack(command)
    if hit:
        return hit

    for segment in segments:
        prefix, argv = shell_command_words(segment)
        if not argv:
            continue
        binary = os.path.basename(argv[0])
        if binary == "git":
            hit = check_git(argv, cwd, prefix)
        elif binary == "aws":
            hit = check_aws(argv)
        else:
            hit = None
        if hit:
            return hit
    return None


# --------------------------------------------------------------------------
# The bounded shell, build ticket 139
# --------------------------------------------------------------------------


def shell_list():
    """The command list the policy bounds `shell` to, or None when it is unbounded."""
    entries = [e for e in HYDRA_CONFIG["allow"] if e["capability"] == "shell"]
    if not entries or any("commands" not in e for e in entries):
        return None
    return [c for e in entries for c in e["commands"]]


def shell_hazard(command):
    """The first thing in `command` the shell would act on and the list cannot read.

    A character walk with the quote state kept, because shlex drops the quotes
    and `grep 'x$' f` and `grep x$HOME f` are the same tokens afterwards. Single
    quotes make everything literal; double quotes still expand `$` and the
    backquote; a backslash outside single quotes takes the next character.
    """
    quote = None
    i = 0
    n = len(command)
    while i < n:
        c = command[i]
        following = command[i + 1] if i + 1 < n else ""
        if quote == "'":
            if c == "'":
                quote = None
        elif c == "\\":
            i += 1
        elif c == "`":
            return "a backquote substitution"
        elif c == "$" and following and not following.isspace() and following != '"':
            return "the expansion `${}`, whose value the gate cannot read".format(following)
        elif quote == '"':
            if c == '"':
                quote = None
        elif c in "'\"":
            quote = c
        elif c in "\n\r":
            return "a newline, which the shell reads as a separator"
        elif c in "<>":
            return "the redirect `{}`".format(c)
        elif c in "()":
            return "the subshell `{}`".format(c)
        elif c == "&":
            if following != "&":
                return "the operator `&`"
            i += 1
        elif c in "*?[":
            return "the unquoted glob `{}`, which the shell may expand into a flag".format(c)
        elif c == "{":
            close = command.find("}", i)
            if close != -1 and ("," in command[i:close] or ".." in command[i:close]):
                return "a brace expansion, which the shell may expand into a flag"
        i += 1
    if quote is not None:
        return "an unbalanced quote, so a command the gate could not split"
    return None


def refused_flag(argv, entry):
    """The first flag in `argv` the list entry refuses, or None.

    A long option matches its own abbreviations too, because GNU getopt and
    git both accept a unique prefix: `git diff --outp=f` is `--output=f`.
    """
    for token in argv[len(entry["argv"]) :]:
        if not token.startswith("-"):
            continue
        name = token.split("=", 1)[0]
        for flag in entry.get("refuse", []):
            if token == flag or token.startswith(flag + "="):
                return flag
            if flag.startswith("--") and name.startswith("--") and len(name) > 2 and flag.startswith(name):
                return flag
            short = len(flag) == 2 and flag[0] == "-"
            if short and not token.startswith("--") and flag[1] in token[1:]:
                return flag
    return None


def read_roots():
    """Where `file_read` reaches under this policy, resolved; None for anywhere."""
    names = scopes_for("file_read")
    if "anywhere" in names:
        return None
    return [HYDRA_CONFIG["scopes"][s] for s in names if s in HYDRA_CONFIG["scopes"]]


def shell_path_candidates(token):
    """What one argument might name as a path: itself, a value after `=`, and
    the value glued to a short flag, `-f/etc/hosts`."""
    yield token
    if "=" in token:
        yield token.split("=", 1)[1]
    if token.startswith("-") and not token.startswith("--") and len(token) > 2:
        yield token[2:]


def bounded_shell_violation(command, commands, cwd):
    """What the list refuses in `command`, or None.

    The list is the first filter, and the seatbelt `src/sandbox.rs` composes
    for a bounded shell is the guarantee: a command on the list can still write
    (`sed -n 'w f'` names no flag), and the kernel is what refuses it. So this
    refuses rather than interprets. It splits on a pipe, `;`, `&&` and `||`
    with the floor's own `split_segments`, and refuses anything else the
    shell would act on before the words reach the binary:
    redirects, substitutions, expansions, globs and background jobs. Each
    segment must then start with the words of one list entry and carry none of
    its refused flags, and every argument must resolve inside the policy's
    `file_read` scopes, which is where `realpath` catches a symlink out.
    """
    if not command.strip():
        return "an empty command"
    hazard = shell_hazard(command)
    if hazard:
        return hazard
    try:
        segments = split_segments(command)
    except ValueError:
        return "a command the gate could not split"
    roots = read_roots()
    if roots is not None and not any(inside(resolve(cwd, cwd), r) for r in roots):
        return "the working directory {}, outside what the policy reads".format(cwd)
    # `shell_hazard` has already refused every unquoted operator but these
    # four, so what `split_segments` splits on here is a real separator. A
    # quoted `'|'` is split as well, which refuses a pattern rather than
    # admitting a command, the direction this errs in.
    for argv in segments:
        matches =[c for c in commands if argv[: len(c["argv"])] == c["argv"]]
        if not matches:
            longer = any(len(c["argv"]) > 1 and c["argv"][0] == argv[0] for c in commands)
            name = " ".join(argv[:2] if longer else argv[:1])
            return "`{}`, which is not on its list".format(name)
        for entry in matches:
            flag = refused_flag(argv, entry)
            if flag:
                return "`{} {}`, which its list refuses".format(" ".join(entry["argv"]), flag)
        if roots is None:
            continue
        for token in argv[1:]:
            for candidate in shell_path_candidates(token):
                path = resolve(os.path.expanduser(candidate), cwd)
                if not any(inside(path, r) for r in roots):
                    return "the argument {}, which resolves to {}, outside what the policy reads".format(
                        token, path
                    )
    return None


# --------------------------------------------------------------------------
# Policy
# --------------------------------------------------------------------------


# --------------------------------------------------------------------------
# `mcp_call` scoped to named servers, build ticket 140
# --------------------------------------------------------------------------


def mcp_server_list():
    """The servers the policy scopes `mcp_call` to, or None when it names none."""
    entries = [e for e in HYDRA_CONFIG["allow"] if e["capability"] == "mcp_call"]
    if not entries or any("servers" not in e for e in entries):
        return None
    return [s for e in entries for s in e["servers"]]


def mcp_server_violation(tool, servers):
    """Why `tool` reaches no server on the list, or None when it reaches one.

    Only a prefix of `mcp__` carries the server in the tool's name, as
    `mcp__<server>__<tool>`. `cursor-agent` spells `MCP:<tool>` and `agy`
    names one tool for every server, so neither says which server a call
    reaches, and a list refuses both.

    The server part has to equal a listed server, not start with one. A name
    splits into server and tool one way only when the tool part neither
    starts with `_` nor holds `__`; otherwise `mcp__hydra___x` is server
    `hydra_` as easily as `hydra`, and `mcp__hydra__evil__x` is server
    `hydra__evil`. Build ticket 142. Hydra's own tools are single words.
    """
    prefix = HYDRA_CONFIG.get("mcp_prefix")
    if prefix == "mcp__":
        for server in servers:
            head = "mcp__" + server + "__"
            if not tool.startswith(head):
                continue
            name = tool[len(head):]
            if name and not name.startswith("_") and "__" not in name:
                return None
        return "a server the list does not name"
    return "no server in its name for the list to match"


def capability_of(tool):
    # A prefix on two providers and the provider's own spelling on each:
    # `mcp__<server>__<tool>` on claude, `MCP:<tool>` on cursor. `agy` names one
    # tool, `call_mcp_tool`, so its config carries no prefix and the table
    # answers for it like any other name. An empty string here would match every
    # tool, which is why the absent case is null rather than "".
    prefix = HYDRA_CONFIG.get("mcp_prefix")
    if prefix and tool.startswith(prefix):
        return "mcp_call"
    return HYDRA_CONFIG["tools"].get(tool)


def wrong_dialect_envelope(payload):
    """Another provider's hook envelope, or None when the payload matches ours.

    `beforeReadFile` is Cursor's and `toolCall` is `agy`'s. A gate compiled for
    one dialect reads only that dialect's shape; a payload that carries the
    other's key is refused rather than unwrapped, because unwrapping would leave
    the real `tool_name` unchecked. Contract 7.7's replay sends the normalized
    shape and carries neither key.
    """
    dialect = HYDRA_CONFIG["dialect"]
    has_before_read = payload.get("hook_event_name") == "beforeReadFile"
    # Key presence, whatever the value. `"toolCall": null` or `[]` is still
    # agy's envelope, and reading it as ours would check a `tool_name` the
    # sender never meant as the call.
    has_tool_call = "toolCall" in payload
    if dialect == "claude" and (has_before_read or has_tool_call):
        if has_before_read:
            return "cursor's beforeReadFile"
        return "agy's toolCall"
    if dialect == "cursor" and has_tool_call:
        return "agy's toolCall"
    if dialect == "agy" and has_before_read:
        return "cursor's beforeReadFile"
    return None


def as_tool_call(payload):
    """The payload as `evaluate` reads it: a tool name, its input, a cwd.

    Three shapes reach here and only one is already in this shape.

    Cursor's `beforeReadFile` carries no `tool_name`. Measured on
    2026.09.02-c22c1a3, 2026-09-06: the path is a top-level `file_path`, the
    file's content rides beside it, and there is no `cwd`. It is a read, so it is
    evaluated as the provider's `Read` tool with that path, which is the row the
    table already holds for it. Only a gate compiled for `cursor` unwraps it.

    `agy` sends `toolCall.name` and `toolCall.args` in camelCase protojson, with
    no `cwd` field at all. Measured on 1.1.26, 2026-09-06. Two things stand in
    for the cwd, in order: `run_command` puts the directory it would run in on
    `args.Cwd`, and every payload carries `workspacePaths`, whose first entry is
    the worktree Hydra passed on `--add-dir`. Falling back to the compiled
    `worktree` scope, which `evaluate` does when both are absent, would resolve a
    relative path against the run's own checkout, and that is the same directory
    in every launch Hydra makes. Only a gate compiled for `agy` unwraps it.

    Contract 7.7's read-time re-evaluation sends the normalized shape for every
    provider, which carries neither envelope, so the same script answers the
    live hook and the replay.
    """
    dialect = HYDRA_CONFIG["dialect"]
    if dialect == "cursor" and payload.get("hook_event_name") == "beforeReadFile":
        return {
            "tool_name": "Read",
            "tool_input": {"file_path": payload.get("file_path")},
            "cwd": payload.get("cwd"),
        }
    if dialect == "agy":
        call = payload.get("toolCall")
        if isinstance(call, dict):
            # `args` goes through as it arrived. One that is not an object,
            # an explicit null included, reaches `evaluate` as a `tool_input`
            # it cannot read and is refused there, rather than emptied here
            # into a command line of nothing. A missing `args` leaves the key
            # out, so `evaluate` reads it as absent.
            paths = payload.get("workspacePaths")
            workspace = paths[0] if isinstance(paths, list) and paths else None
            unwrapped = {"tool_name": call.get("name")}
            own_cwd = None
            if "args" in call:
                args = call["args"]
                unwrapped["tool_input"] = args
                own_cwd = args.get("Cwd") if isinstance(args, dict) else None
            unwrapped["cwd"] = own_cwd or workspace
            return unwrapped
    return payload


def scopes_for(capability):
    return [
        entry.get("scope")
        for entry in HYDRA_CONFIG["allow"]
        if entry["capability"] == capability
    ]


# The URL field of each fetch tool in the dialect tables. `claude`'s `WebFetch`
# and Cursor's `Fetch` send `url`, the second read off the normalizer's own
# mapping of `webFetchToolCall`. `agy`'s `Url` on `read_url_content` follows the
# PascalCase of every field measured on that provider and is itself unmeasured.
# `codex`'s `webrun`, measured on 0.160.0 on 2026-10-21, takes a list under
# `open` and names each URL in that entry's `ref_id`. `codex` has no other
# hooked fetch tool. The search tools, `WebSearch` and `search_web`, carry a
# query rather than a URL and are left out on purpose: a query that mentions
# `files.upload` sends nothing to Slack.
FETCH_URL_FIELDS = {
    "WebFetch": "url",
    "Fetch": "url",
    "read_url_content": "Url",
}


def fetch_urls(tool, tool_input):
    """The URL strings a fetch tool names in its arguments."""
    if tool == "webrun":
        opened = tool_input.get("open")
        if not isinstance(opened, list):
            return []
        refs = [
            entry.get("ref_id") if isinstance(entry, dict) else None
            for entry in opened
        ]
        return [ref for ref in refs if isinstance(ref, str) and ref]
    field = FETCH_URL_FIELDS.get(tool)
    if field is None:
        return []
    url = tool_input.get(field)
    if not isinstance(url, str) or not url:
        return []
    return [url]


def slack_violation_in_fetch(tool, tool_input):
    """What the floor's Slack rules refuse in a fetch tool's URL, or None."""
    for url in fetch_urls(tool, tool_input):
        hit = check_slack(url)
        if hit:
            return hit
    return None


def subagent_way_out():
    # Build ticket 247: a refused subagent is told what to do instead. A gated
    # interactive session's launcher listens on a socket beside this script,
    # bound after it was compiled, so the test is made here and not at compile
    # time. It is the same test the face makes before it lists `panel`.
    socket = HYDRA_CONFIG.get("seats_socket")
    if socket and os.path.lexists(socket):
        return (
            " Ask this session's launcher for an approved panel with the `panel` "
            "tool instead."
        )
    return (
        " Ask the human to launch the agent from outside this run with "
        "`hydra run`."
    )


def evaluate(payload):
    """(allowed, reason) for one tool call."""
    envelope = wrong_dialect_envelope(payload)
    if envelope is not None:
        return False, (
            "hydra/wrong-envelope: this gate was compiled for the {} dialect "
            "and the payload carried {}.".format(HYDRA_CONFIG["dialect"], envelope)
        )

    payload = as_tool_call(payload)
    tool = payload.get("tool_name")
    if not isinstance(tool, str) or not tool:
        return False, "hydra/no-tool-name: the payload named no tool"

    # A missing `tool_input` stays `{}` for tools the table names no field on:
    # `Task`, `Agent`, `mcp__*` and the `provider_native` rows carry optional
    # arguments the gate does not resolve a path from. A present `tool_input` that is not
    # an object is refused, because coercing it to `{}` would empty a shell
    # command or a path field the gate must read. Presence is the key, so an
    # explicit null is present and refused like `true` or a list.
    if "tool_input" not in payload:
        tool_input = {}
    else:
        tool_input = payload["tool_input"]
    if not isinstance(tool_input, dict):
        return False, (
            "hydra/bad-payload: {} carries tool_input the gate cannot read as an "
            "object.".format(tool)
        )
    cwd = payload.get("cwd")
    if isinstance(cwd, str) and "\0" in cwd:
        # No POSIX path holds a NUL, so no real call carries one. Python 3.9
        # let it through `os.path.realpath` and the call was allowed; 3.11 and
        # later raise ValueError there and the gate answered `gate-error`.
        # One answer on every Python, decided on map 130 (build 331): refuse.
        return False, (
            "hydra/bad-payload: {} carries a cwd with a NUL byte in it, which "
            "no path can hold.".format(tool)
        )
    if not isinstance(cwd, str) or not cwd:
        cwd = HYDRA_CONFIG["scopes"].get("worktree") or os.getcwd()

    capability = capability_of(tool)
    if capability is None:
        # 7.1, and it is deliberate that this fires under `permissive` too. A
        # self-update that renames a tool breaks the next run loudly instead of
        # quietly widening what a child may do.
        return False, (
            "hydra/unknown-tool: {} is not in Hydra's capability table for this "
            "provider. The table is stale or the provider renamed a tool.".format(tool)
        )

    # A row split on one argument, build ticket 426: agy's `manage_task` keeps
    # its capability for `list`, `kill` and `status`, and `send_input`, which
    # writes to a running command's stdin, is `opaque_shell` like
    # `send_command_input`. Anything but a kept string, a missing field
    # included, takes the refused side, so a renamed field fails closed.
    split = HYDRA_CONFIG.get("action_rows", {}).get(tool)
    if split is not None:
        action = tool_input.get(split["field"])
        if not isinstance(action, str) or action not in split["kept"]:
            capability = "opaque_shell"

    pairs = target_paths(tool, tool_input, cwd)
    paths = [folded for folded, _, _ in pairs]
    shown = {folded: printed for folded, printed, _ in pairs}
    written = {folded: raw for folded, _, raw in pairs}
    path = paths[0] if paths else None

    def facts(folded, lands):
        """What a path refusal adds after its entry, build ticket 320."""
        link = link_crossed(written[folded], cwd, lands)
        return resolution_facts(written[folded], shown[folded], link)

    # Own-read carve-out, before the denied-parent check. A Cursor run's
    # `cursor-data/` sits under the spawn directory, a denied parent since
    # ticket 40, and is not a read scope, so without this a `file_read` of
    # the files the provider wrote there (the terminal files `awaitToolCall`
    # is answered from) is refused as out-of-scope. Every policy that grants
    # `file_read` at all is covered; `judge` grants none and falls through.
    # A gate compiled before this key existed reads it as empty, the same
    # default `own_write_paths` uses, so a missing key cannot crash the
    # script open on `claude`.
    if capability == "file_read" and path is not None:
        for own in HYDRA_CONFIG.get("own_read_paths", []):
            if inside(path, own) and scopes_for(capability):
                return True, "hydra/allow: policy {} allows {}.".format(
                    HYDRA_CONFIG["policy"], capability
                )

    # The path denials of 7.5, before the policy is consulted at all. This is
    # where `permissive` stops being permissive.
    if capability == "file_write":
        # A write the gate cannot place is a write it cannot check. Under the
        # four scoped policies `hydra/no-path` below already refuses it; under
        # `permissive` the `anywhere` branch used to pass it, so a write row
        # whose field name the table got wrong, or a provider that renamed the
        # field, was a write to a denied path the gate reported as an allow.
        # The two `agy` rows the table marks unmeasured are the case in point.
        if not paths:
            return False, (
                "hydra/no-path: {} is a write and named no path the gate could "
                "check, so it is refused under every policy.".format(tool)
            )
        for write_path in paths:
            protected = protected_root(write_path)
            if protected is not None:
                return False, (
                    "hydra/protected-path: {} writes {}, under {}, denied under "
                    "every policy by harness spec 7.5.".format(
                        tool, shown[write_path], protected
                    )
                    + facts(write_path, lambda p: protected_root(p) is not None)
                )
            # Where a later launch would load a plugin from, build ticket 257.
            # A plugin is code the provider runs in its own process, and on
            # `claude` it can approve what this script refused. Ahead of the
            # skill roots below because `.claude/skills/` is both. A gate
            # compiled before the keys existed reads them as empty.
            marker = HYDRA_CONFIG.get("plugin_manifest_dir")
            if marker and marker in write_path.split(os.sep):
                return False, (
                    "hydra/protected-path: {} writes {}, inside a {} directory, "
                    "a plugin a later launch would load, denied under every "
                    "policy.".format(tool, shown[write_path], marker)
                )
            for root in HYDRA_CONFIG.get("plugin_write_paths", []):
                if inside(write_path, root):
                    return False, (
                        "hydra/protected-path: {} writes {}, under {}, where a "
                        "later launch loads a plugin, denied under every "
                        "policy.".format(tool, shown[write_path], root)
                    )
            # The skill roots Hydra linked into the worktree (6.4). A write there
            # replaces a link, so the tool-level write is refused under every
            # policy. The shell floor does not read this list on purpose: three of
            # the four providers read a SKILL.md with `cat`, and a command that names
            # the root is how they do it. Build ticket 44, narrowed the same day
            # after `ls -la .claude/skills/` on run 01a09405-f451 was refused.
            for root in HYDRA_CONFIG.get("write_denied_worktree_paths", []):
                if inside(write_path, root):
                    return False, (
                        "hydra/protected-path: {} writes {}, under {}, the skills "
                        "Hydra linked for this run, denied under every policy by "
                        "harness spec 6.4.".format(tool, shown[write_path], root)
                    )

    # The same list, reached through the capability that carries no path field
    # at all. An MCP tool's arguments are whatever its server declared, so there
    # is no field to name in the table and nothing for `target_path` to read.
    # Until build ticket 59 that meant `permissive` let an MCP tool write the
    # corpus: the deny list was applied to `file_write` and to `shell`, and
    # `mcp_call` met neither. `config/mcp.md` admits no writing server today, so
    # nothing had fired; the gun was loaded. The check is the raw pass of
    # `protected_path_named_by` over every string the call carries, which is
    # coarse in the same direction and for the same reason. Build ticket 348 adds
    # a second pass after it, which resolves the relative paths the raw pass
    # cannot see.
    if capability == "mcp_call":
        protected = protected_path_named_in(tool_input)
        if protected is not None:
            return False, (
                "hydra/protected-path: an argument of {} names {}, denied under "
                "every policy by harness spec 7.5. An MCP call carries no path "
                "field for the gate to check, so one that names a protected path "
                "is refused whole.".format(tool, protected)
            )
        named = protected_path_resolved_in(tool_input, cwd)
        if named is not None:
            protected, named_facts = named
            return False, (
                "hydra/protected-path: an argument of {} names {}, denied under "
                "every policy by harness spec 7.5.{}".format(
                    tool, protected, named_facts
                )
            )

    # A fetch tool's argument is a URL, and `file://` is a scheme. Whether any of
    # the four providers dereferences one is not measured; the check costs the
    # same raw pass `mcp_call` pays and refuses only a URL that spells a
    # protected path.
    if capability == "network_read":
        protected = protected_path_named_in(tool_input)
        if protected is not None:
            return False, (
                "hydra/protected-path: an argument of {} names {}, denied under "
                "every policy by harness spec 7.5.".format(tool, protected)
            )
        if not HYDRA_CONFIG["floor_lifted"]:
            hit = slack_violation_in_fetch(tool, tool_input)
            if hit:
                return False, (
                    "hydra/floor: the pattern floor refuses {}. Lift it for one run "
                    "with --allow-floor-escape.".format(hit)
                )

    # The same list, reached through the capability that carries no path.
    if capability == "shell":
        raw_command = tool_input.get(HYDRA_CONFIG["command_field"], "")
        # A shell row the gate cannot read is a shell row it cannot check: the
        # floor below runs on the string and nothing else. Measured 2026-09-22
        # on a compiled gate: `command: 123` and `command: null` both came back
        # `hydra/allow` with the floor never consulted.
        if not isinstance(raw_command, str):
            return False, (
                "hydra/bad-payload: {} carries no command string for the gate "
                "to read.".format(tool)
            )
        if raw_command:
            named = protected_path_named_by(raw_command, cwd)
            if named is not None:
                protected, named_facts = named
                return False, (
                    "hydra/protected-path: the command names {}, denied under "
                    "every policy by harness spec 7.5.{} A shell command carries "
                    "no path for the gate to check, so one that names a protected "
                    "path is refused whole.".format(protected, named_facts)
                )

    allowed_scopes = scopes_for(capability)
    if not allowed_scopes:
        reason = "hydra/capability: policy {} does not allow {} ({}).".format(
            HYDRA_CONFIG["policy"], capability, tool
        )
        if capability == "subagent_spawn":
            reason += subagent_way_out()
        return False, reason

    if capability in ("file_read", "file_write"):
        if "anywhere" in allowed_scopes:
            pass
        elif not paths:
            return False, (
                "hydra/no-path: policy {} scopes {} and {} named no path to "
                "check.".format(HYDRA_CONFIG["policy"], capability, tool)
            )
        else:
            roots = [
                HYDRA_CONFIG["scopes"][name]
                for name in allowed_scopes
                if name in HYDRA_CONFIG["scopes"]
            ]
            def in_scope(p):
                return any(inside(p, root) for root in roots)

            for scoped_path in paths:
                if not in_scope(scoped_path):
                    return False, (
                        "hydra/out-of-scope: policy {} allows {} inside {} and "
                        "{} is outside it.".format(
                            HYDRA_CONFIG["policy"],
                            capability,
                            " or ".join(allowed_scopes),
                            shown[scoped_path],
                        )
                        + facts(scoped_path, lambda p: not in_scope(p))
                    )

    # An `mcp_call` the policy scopes to a list of servers, build ticket 140.
    # After the capability check, so a policy with no `mcp_call` still says
    # `capability`, and after the protected-path pass above, which it does
    # not replace.
    servers = mcp_server_list() if capability == "mcp_call" else None
    if servers is not None:
        hit = mcp_server_violation(tool, servers)
        if hit:
            return False, (
                "hydra/mcp-server: policy {} calls MCP tools only on {}, and {} "
                "has {}.".format(
                    HYDRA_CONFIG["policy"], ", ".join(servers), tool, hit
                )
            )

    # A shell the policy bounds to a list, map ticket 82 answer 3. After the
    # capability check, so a policy with no shell still says `capability`, and
    # before the floor, which it does not replace: the floor still reads git.
    commands = shell_list() if capability == "shell" else None
    if commands is not None:
        command = tool_input.get(HYDRA_CONFIG["command_field"], "")
        hit = bounded_shell_violation(command, commands, cwd)
        if hit:
            return False, (
                "hydra/shell-list: policy {} runs only the commands its list names, "
                "and this command has {}.".format(HYDRA_CONFIG["policy"], hit)
            )

    if capability == "shell" and not HYDRA_CONFIG["floor_lifted"]:
        command = tool_input.get(HYDRA_CONFIG["command_field"], "")
        if isinstance(command, str) and command:
            hit = floor_violation(command, cwd)
            if hit:
                return False, (
                    "hydra/floor: the pattern floor refuses {}. Lift it for one run "
                    "with --allow-floor-escape.".format(hit)
                )

    return True, "hydra/allow: policy {} allows {}.".format(
        HYDRA_CONFIG["policy"], capability
    )


def apply_cwd_env(payload, inherited_pwd):
    """Set PWD from one batch payload's cwd before `evaluate`.

    Only the batch entry calls this. The live hook inherits the child's
    environment, where PWD is the run's working directory, and that path is
    left as it was. A batch cannot set PWD once on the process: two calls in
    one record can carry different cwds, and the gate expands `$PWD` out of
    its environment per call. A payload with no usable cwd gets the PWD the
    interpreter started with, not the previous payload's.
    """
    cwd = payload.get("cwd") if isinstance(payload, dict) else None
    if isinstance(cwd, str) and cwd:
        os.environ["PWD"] = cwd
    elif inherited_pwd is None:
        os.environ.pop("PWD", None)
    else:
        os.environ["PWD"] = inherited_pwd


def decide_payload(dialect, payload):
    """One answer dict for one hook payload."""
    if not isinstance(payload, dict):
        return answer_for(
            dialect, False, "hydra/bad-payload: the hook payload was not an object"
        )
    # Whatever `evaluate` raises is answered as a deny in the caller's own
    # shape. A traceback is exit 1 and nothing on stdout, which `codex` reads
    # as permission (SECURITY.md) and `claude` reads as a non-blocking error;
    # measured 2026-09-22 with `cwd: 5` on a compiled gate, which died in
    # `os.path.join`. That path is handled above now. Since build ticket 93,
    # `tests/gate.rs::evaluate_raise_is_answered_as_a_deny` drives this handler
    # by writing a non-string `scopes.worktree` into a compiled gate's config,
    # which makes `inside` raise.
    try:
        allowed, reason = evaluate(payload)
    except Exception as err:  # noqa: BLE001, the point is to catch everything
        allowed, reason = False, (
            "hydra/gate-error: the gate raised {} while evaluating this call, "
            "and a gate that cannot decide refuses.".format(type(err).__name__)
        )
    return answer_for(dialect, allowed, reason)


def decide_batch_entry(dialect, payload, inherited_pwd):
    """One answer for one payload of a batch, never a raise.

    `os.environ` refuses a cwd with a NUL in it by raising ValueError. Caught
    here, that is one deny for that payload rather than a traceback that
    loses the answers for every other payload in the batch.
    """
    try:
        apply_cwd_env(payload, inherited_pwd)
    except Exception as err:  # noqa: BLE001, one bad payload is one deny
        return answer_for(
            dialect,
            False,
            "hydra/gate-error: the gate raised {} setting PWD from this call's "
            "cwd, and a gate that cannot decide refuses.".format(type(err).__name__),
        )
    return decide_payload(dialect, payload)


def write_batch(dialect, answers):
    sys.stdout.write(json.dumps(answers))
    sys.stdout.write("\n")


def wrong_dialect_reason(dialect):
    return (
        "hydra/wrong-dialect: this gate was compiled for the {} dialect and "
        "was asked in {}.".format(HYDRA_CONFIG["dialect"], dialect)
    )


def check_dialect(dialect):
    """Return a wrong-dialect reason, or None when argv matches the compile."""
    if dialect not in DIALECTS:
        deny_without_dialect(
            "no response dialect on the command line, so the answer cannot be "
            "spoken in a shape the caller is known to read"
        )
    # The config names the provider this gate was compiled for, and argv names
    # the shape the caller reads. Both name one binary, so a mismatch means
    # something is wired wrong, and a gate that shrugged and answered anyway
    # would be answering with the wrong provider's tool table.
    if dialect != HYDRA_CONFIG["dialect"]:
        return wrong_dialect_reason(dialect)
    return None


def main_single(dialect):
    wrong = check_dialect(dialect)
    if wrong is not None:
        respond(dialect, False, wrong)
        return

    try:
        raw = sys.stdin.read()
        payload = json.loads(raw) if raw.strip() else {}
    except (ValueError, RecursionError):
        # A document nested past the interpreter's limit raises RecursionError,
        # not ValueError, and used to be a traceback: measured 2026-09-22 at a
        # depth of five thousand.
        respond(dialect, False, "hydra/bad-payload: the hook payload was not JSON")
        return

    answer = decide_payload(dialect, payload)
    if "--record-refusals" in sys.argv[2:]:
        try:
            record_refusal(payload, answer)
        except Exception as err:  # noqa: BLE001, evidence must never break a deny
            sys.stderr.write("hydra: cannot record refused command: {}\n".format(err))
    sys.stdout.write(json.dumps(answer))
    sys.stdout.write("\n")


def record_refusal(payload, answer):
    # Only the live hook writes evidence; replay/batch must remain read-only.
    normalized = as_tool_call(payload) if isinstance(payload, dict) else {}
    specific = answer.get("hookSpecificOutput", {})
    denied = (
        specific.get("permissionDecision") == "deny"
        or answer.get("permission") == "deny"
        or answer.get("decision") == "deny"
    )
    tool = normalized.get("tool_name")
    inputs = normalized.get("tool_input", {})
    command = (
        inputs.get(HYDRA_CONFIG["command_field"])
        if isinstance(inputs, dict) else None
    )
    if denied and isinstance(tool, str):
        call_id = normalized.get("tool_use_id") or normalized.get("tool_call_id")
        row = {
            "type": "gate_refusal",
            "tool": tool,
            "call_id": call_id if isinstance(call_id, str) else None,
        }
        if capability_of(tool) == "shell" and isinstance(command, str):
            encoded = command.encode("utf-8", errors="replace")
            row["command"] = encoded[:65536].decode("utf-8", errors="ignore")
            row["command_truncated"] = len(encoded) > 65536
        else:
            # Build 339. The arguments may name what the policy hides, a path or
            # a URL, so the row keeps their hash and not their text. A Rust reader
            # reproduces it from the call's `tool_input` with the same encoding.
            serialized = json.dumps(
                inputs, sort_keys=True, separators=(",", ":"), ensure_ascii=False,
            )
            row["arguments_sha256"] = hashlib.sha256(
                serialized.encode("utf-8", errors="surrogatepass")
            ).hexdigest()
        row["reason"] = (specific.get("permissionDecisionReason")
                         or answer.get("reason") or answer.get("user_message"))
        fd = os.open(
            HYDRA_CONFIG["refusals_file"],
            os.O_WRONLY | os.O_CREAT | os.O_APPEND | os.O_NOFOLLOW | os.O_NONBLOCK,
            0o600,
        )
        try:
            data = (json.dumps(row) + "\n").encode("utf-8")
            if os.write(fd, data) != len(data):
                raise OSError("short refusal write")
        finally:
            os.close(fd)


def main_batch(dialect):
    wrong = check_dialect(dialect)
    if wrong is not None:
        write_batch(dialect, [answer_for(dialect, False, wrong)])
        return

    try:
        raw = sys.stdin.read()
        payloads = json.loads(raw) if raw.strip() else []
    except (ValueError, RecursionError):
        write_batch(
            dialect,
            [answer_for(dialect, False, "hydra/bad-payload: the hook payload was not JSON")],
        )
        return

    if not isinstance(payloads, list):
        write_batch(
            dialect,
            [
                answer_for(
                    dialect,
                    False,
                    "hydra/bad-payload: the batch entry expected a JSON array",
                )
            ],
        )
        return

    inherited_pwd = os.environ.get("PWD")
    write_batch(
        dialect,
        [decide_batch_entry(dialect, payload, inherited_pwd) for payload in payloads],
    )


def main():
    dialect = sys.argv[1] if len(sys.argv) > 1 else None
    batch = len(sys.argv) > 2 and sys.argv[2] == "batch"
    if batch:
        main_batch(dialect)
    else:
        main_single(dialect)


if __name__ == "__main__":
    main()
