import json
import os
import re
import subprocess
import time
from typing import Any

UID = machine.succeed("id -u alice").strip()
BUS = f"DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/{UID}/bus XDG_RUNTIME_DIR=/run/user/{UID}"
OUT = "/home/alice/out.txt"
EDITOR_LOG = "/tmp/editor.log"


def as_alice(cmd):
    return f"su - alice -c '{BUS} {cmd}'"


def journal():
    return machine.succeed(f"journalctl _UID={UID} --no-pager -o cat")


def count(pattern):
    return journal().count(pattern)


def key_event(qcode, down):
    qmp = machine.qmp_client
    assert qmp is not None
    args: Any = {
        "events": [{"type": "key", "data": {"down": down, "key": {"type": "qcode", "data": qcode}}}]
    }
    qmp.send("input-send-event", args)


held_until = 0.0


def hold_f8(ms, key="f8"):
    global held_until
    machine.send_monitor_command(f"sendkey {key} {ms}")
    held_until = time.monotonic() + ms / 1000


def wait_released():
    # The key is held for ms by QEMU after the command returns. The compositor repeats a held key to
    # whatever has focus, so a window closed before the release hands the repeat to the editor,
    # which starts a recording of its own.
    time.sleep(max(0.0, held_until - time.monotonic()) + 0.2)


def wait_log(pattern, before, what, timeout=60):
    machine.wait_until_succeeds(
        f"test $(journalctl _UID={UID} --no-pager -o cat | grep -cF -- '{pattern}') -gt {before}",
        timeout=timeout,
    )
    machine.log(f"saw: {what}")


def mtime(path=OUT):
    return machine.succeed(f"stat -c %y {path}")


def unsaved():
    # Text Editor inhibits logout while a buffer holds changes it has not written, so the session
    # manager says whether the buffer is clean. The title bar shows the same with a dot before the name.
    out = machine.succeed(
        as_alice(
            "gdbus call --session -d org.gnome.SessionManager -o /org/gnome/SessionManager"
            " -m org.gnome.SessionManager.IsInhibited 1"
        )
    ).strip()
    assert out in ("(true,)", "(false,)"), out
    return out == "(true,)"


def save(path=OUT, clean=True, timeout=60):
    """Ctrl+S, then wait until the file is written and the editor holds nothing unsaved.

    Text Editor writes by renaming, so a new mtime means the whole file is there. It writes an unmodified
    buffer too. While it is busy with a draft (3 s after a change) or with the end of a save, its save
    action is off and Ctrl+S does nothing, which the VM showed as a buffer with a dot in the title and a
    file that stayed old. A key typed just before Ctrl+S can also reach the editor after it. So wait for
    the write and for a clean buffer, and press Ctrl+S again while the editor still holds changes.
    clean=False is for other editors, which the session manager's answer does not describe."""
    start = time.monotonic()
    attempt = 0
    while True:
        attempt += 1
        before = mtime(path)
        machine.send_key("ctrl-s")
        patience = time.monotonic() + 5
        while mtime(path) == before and time.monotonic() < patience:
            time.sleep(0.1)
        if mtime(path) != before:
            if not clean:
                return
            for _ in range(20):
                if not unsaved():
                    if attempt > 1:
                        machine.log(f"save: clean after {attempt} Ctrl+S in {time.monotonic() - start:.1f} s")
                    return
                time.sleep(0.1)
            machine.log(f"save: Ctrl+S {attempt} wrote the file but the editor still holds changes")
        else:
            machine.log(f"save: Ctrl+S {attempt} wrote nothing in 5 s (unsaved: {unsaved() if clean else '?'})")
        if time.monotonic() - start > timeout:
            raise AssertionError(f"{path} was not saved by {attempt} Ctrl+S in {timeout} s")


def shell_eval(js):
    machine.succeed("cat > /tmp/shell.js <<'EOF'\n" + js + "\nEOF")
    return machine.succeed(
        as_alice(
            'gdbus call --session -d org.gnome.Shell -o /org/gnome/Shell -m org.gnome.Shell.Eval "$(cat /tmp/shell.js)"'
        )
    )


def screen_text():
    # The driver's OCR preprocessing loses light text on the dark candidate popup now and then,
    # so the raw screenshot is read as well. get_screen_text_variants catches it but takes minutes.
    path = os.path.join(machine.out_dir, "screen-text.png")
    machine.screenshot(path)
    raw = subprocess.run(["tesseract", path, "-", "--psm", "3"], capture_output=True, text=True, check=True).stdout
    return machine.get_screen_text() + "\n" + raw


def saved_text(path=OUT):
    return machine.succeed(f"cat {path}")


def clear_document():
    machine.send_key("ctrl-a")
    machine.send_key("delete")
    save()
    assert saved_text() == "", saved_text()


def select_back(n):
    machine.send_key("end")
    for _ in range(n):
        machine.send_key("shift-left")
    time.sleep(0.5)


def set_option(key, value, logged):
    n = count(logged)
    machine.succeed(
        "cat > /tmp/set-option.sh <<'EOF'\n"
        "gdbus call --session -d org.fcitx.Fcitx5 -o /controller"
        " -m org.fcitx.Fcitx.Controller1.SetConfig"
        ' "fcitx://config/addon/sstt" "<{\'$1\': <\'$2\'>}>"\n'
        "EOF"
    )
    machine.succeed(as_alice(f"sh /tmp/set-option.sh {key} {value}"))
    wait_log(logged, n, f"{key}={value}", 30)


def set_rewrite_on_selection(on):
    set_option("RewriteOnSelection", "True" if on else "False", f"rewrite_on_selection={'on' if on else 'off'}")


def set_mode(mode):
    set_option("Mode", mode, f"config: mode={mode}")
    conf = machine.succeed("cat /home/alice/.config/fcitx5/conf/sstt.conf")
    machine.log(f"sstt.conf: {conf!r}")
    assert (f"\nMode={mode}" in "\n" + conf) == (mode != "TapOrHold"), conf


def set_tap_milliseconds(ms):
    set_option("TapMilliseconds", str(ms), f"tap_ms={ms}")


def titles():
    return shell_eval("global.get_window_actors().map(a => a.meta_window.title).join('|')")


def activate(title):
    def go(_):
        out = shell_eval(
            "Main.overview.hide(); let w = global.get_window_actors().map(a => a.meta_window)"
            f".find(w => w.title.includes('{title}'));"
            " if (w) { w.activate(global.get_current_time()); }"
            " global.display.focus_window ? global.display.focus_window.title : 'none'"
        )
        machine.log(f"activate {title}: {out}")
        return title in out

    retry(go, 60)
    machine.sleep(3)


def recordings_started(kind):
    return len(re.findall(rf"-> Recording \{{[^}}]*kind: {kind}", journal()))


def dictations_sent(since):
    sent = [json.loads(line) for line in mock_requests().splitlines()][since:]
    return [b for b in sent if "<instruction>" not in b["messages"][-1]["content"]]


# The addon reads PRIMARY with a 100 ms limit and refuses the rewrite when the owner is slower, which a
# busy VM does to Firefox and Text Editor now and then. That refusal is logged with this reason.
PRIMARY_SLOW = "PRIMARY did not answer within 100 ms"


def hold_until(hold_ms, key, went_on):
    """Hold key until went_on() says the request went on. Hold it again only when the addon refused
    because PRIMARY was too slow, which says nothing about the request."""
    for attempt in range(1, 6):
        slow = count(PRIMARY_SLOW)
        hold_f8(hold_ms, key)
        retry(lambda _: went_on() or count(PRIMARY_SLOW) > slow, 120)
        if went_on():
            return
        machine.log(f"{PRIMARY_SLOW} (attempt {attempt}); holding {key} again")
    raise AssertionError(f"{PRIMARY_SLOW}, 5 times")


def dictate(wav, hold_ms=800, key="f8"):
    machine.succeed(f"ln -sf {wav} /tmp/sstt-input.wav")
    n = count("aux: 録音中…")
    hold_until(hold_ms, key, lambda: count("aux: 録音中…") > n)
    machine.log("saw: recording")
    return n


def warm_worker():
    if machine.execute("pgrep -f '[s]peech worker'")[0] == 0:
        return
    ready = count("sstt-daemon: worker ready")
    idle = count("-> Idle")
    n = count("aux: 録音中…")
    key_event("f8", True)
    wait_log("aux: 録音中…", n, "recording")
    wait_log("sstt-daemon: worker ready", ready, "worker loaded at the start of a recording", 300)
    machine.send_key("esc")
    wait_log("-> Idle", idle, "daemon back to Idle", 300)
    key_event("f8", False)


def select_inside(after, chosen):
    machine.send_key("end")
    for _ in range(after):
        machine.send_key("left")
    for _ in range(chosen):
        machine.send_key("shift-left")
    time.sleep(0.5)


def rewrites_sent(since):
    sent = [json.loads(line) for line in mock_requests().splitlines()][since:]
    return [b for b in sent if "<instruction>" in b["messages"][-1]["content"]]


def set_llm(mode):
    machine.succeed(f"echo {mode} > /tmp/mock-mode")


def mock_requests():
    return machine.succeed("cat /tmp/mock-requests.jsonl 2>/dev/null || true")


def transcriptions_asked():
    return len(machine.succeed("cat /tmp/mock-transcriptions.jsonl 2>/dev/null || true").splitlines())


def interim_readings():
    return [
        (float(audio), int(chars), float(decode))
        for audio, chars, decode in re.findall(r"interim reading: ([\d.]+) s of audio, (\d+) chars, ([\d.]+) s", journal())
    ]


def pointer_events(*events):
    qmp = machine.qmp_client
    assert qmp is not None
    args: Any = {"events": list(events)}
    qmp.send("input-send-event", args)


def mouse_to(x, y):
    width, height = map(int, re.findall(r"\d+", shell_eval("global.stage.width + 'x' + global.stage.height"))[:2])
    pointer_events(
        {"type": "abs", "data": {"axis": "x", "value": x * 32767 // width}},
        {"type": "abs", "data": {"axis": "y", "value": y * 32767 // height}},
    )


def button(down):
    pointer_events({"type": "btn", "data": {"down": down, "button": "left"}})


def click(x, y, times=1):
    mouse_to(x, y)
    time.sleep(0.2)
    for _ in range(times):
        button(True)
        time.sleep(0.03)
        button(False)
        time.sleep(0.05)


def drag(x0, y0, x1, y1):
    mouse_to(x0, y0)
    time.sleep(0.2)
    button(True)
    for i in range(1, 11):
        mouse_to(x0 + (x1 - x0) * i // 10, y0 + (y1 - y0) * i // 10)
        time.sleep(0.05)
    button(False)


def word_box(word):
    path = os.path.join(machine.out_dir, "word-box.png")
    tsv = ""
    mouse_to(640, 600)
    for _ in range(5):
        time.sleep(0.5)
        machine.screenshot(path)
        tsv = subprocess.run(["tesseract", path, "-", "tsv"], capture_output=True, text=True, check=True).stdout
        for row in tsv.splitlines()[1:]:
            fields = row.split("\t")
            if len(fields) == 12 and fields[11].strip() == word:
                left, top, width, height = map(int, fields[6:10])
                return left, top, width, height
    raise Exception(f"{word!r} not found on the screen:\n{tsv}")


def drag_over(word):
    left, top, width, height = word_box(word)
    drag(left + 2, top + height // 2, left + width - 1, top + height // 2)


def click_on(word, times=1):
    left, top, width, height = word_box(word)
    click(left + width // 2, top + height // 2, times)


try:
    machine.wait_for_unit("mock-llm.service")
    machine.wait_for_unit("display-manager.service")
    machine.wait_for_file(f"/run/user/{UID}/wayland-0")
    machine.wait_for_unit("default.target", "alice")
    machine.wait_until_succeeds(
        "journalctl _UID=" + UID + " --no-pager -o cat | grep -F 'sstt ready'", timeout=120
    )
    machine.wait_until_succeeds(
        "journalctl _UID=" + UID + " --no-pager -o cat | grep -F 'sstt-daemon: serving'",
        timeout=60,
    )
    machine.log("cpu flags: " + machine.succeed("grep -o -w -E 'avx2|fma|f16c|bmi2' /proc/cpuinfo | sort | uniq -c"))

    machine.succeed(f"su - alice -c 'touch {OUT}'")
    machine.succeed(as_alice(f"WAYLAND_DISPLAY=wayland-0 setsid gnome-text-editor {OUT} >{EDITOR_LOG} 2>&1 &"))
    retry(
        lambda _: "out.txt"
        in shell_eval("global.get_window_actors().map(a => a.meta_window.title).join()"),
        300,
    )
    machine.sleep(5)
    def focus_editor(_):
        out = shell_eval(
            "Main.overview.hide(); global.stage.set_key_focus(null);"
            " global.display.focus_window.activate(global.get_current_time());"
            " global.display.focus_window.title + ' ' + global.stage.key_focus"
        )
        machine.log(f"focus: {out}")
        return "(true," in out and "out.txt" in out and "overview" not in out

    retry(focus_editor, 120)
    machine.sleep(5)
    machine.screenshot("editor")

    with subtest("hold F8, speak, see the candidate inline, confirm it"):
        c = count("1 candidate(s)")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s)", c, "candidate shown", 900)
        time.sleep(0.5)
        machine.screenshot("inline")
        screen = screen_text()
        machine.log(f"screen text: {screen!r}")
        assert "fellow" in screen, screen
        machine.send_key("1")
        time.sleep(0.5)
        machine.screenshot("committed")
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert "fellow Americans" in text, text

    with subtest("silence commits nothing"):
        clear_document()
        dictate(silence, 1500)
        wait_log("aux: 音声が聞き取れませんでした", 0, "no speech", 300)
        time.sleep(0.5)
        save()
        assert saved_text() == "", saved_text()

    with subtest("while recording the daemon reads the recording again and the candidate is the whole recording"):
        clear_document()
        warm_worker()
        machine.succeed(f"ln -sf {jfk} /tmp/sstt-input.wav")
        read = len(interim_readings())
        shown = count("interim shown")
        c = count("1 candidate(s)")
        n = count("aux: 録音中…")
        hold_f8(5000)
        wait_log("aux: 録音中…", n, "recording")
        wait_log("1 candidate(s)", c, "candidate shown", 900)
        readings = interim_readings()[read:]
        machine.log(f"interim readings (audio s, chars, decode s): {readings}")
        machine.log(f"interim shown: {count('interim shown') - shown}")
        assert len(readings) >= 2, f"fewer than two readings in 5 s of recording: {readings}"
        lengths = [audio for audio, _, _ in readings]
        assert lengths == sorted(set(lengths)), f"the audio of the readings does not grow: {readings}"
        assert count("interim shown") > shown, "no interim text was shown"
        time.sleep(0.5)
        machine.send_key("1")
        time.sleep(0.5)
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert "fellow Americans" in text and "country" in text, text
        j = journal()
        for secret in ["fellow", "Americans", "country"]:
            assert secret not in j, secret

    with subtest("with ShowInterim off the recording is not read again"):
        clear_document()
        set_option("ShowInterim", "False", "show_interim=off")
        machine.succeed(f"ln -sf {jfk} /tmp/sstt-input.wav")
        read = count("interim reading")
        shown = count("interim shown")
        c = count("1 candidate(s)")
        n = count("aux: 録音中…")
        hold_f8(3000)
        wait_log("aux: 録音中…", n, "recording")
        wait_log("1 candidate(s)", c, "candidate shown", 900)
        assert count("interim reading") == read, "a reading was made"
        assert count("interim shown") == shown
        time.sleep(0.5)
        machine.send_key("1")
        time.sleep(0.5)
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert "fellow Americans" in text and "country" in text, text
        set_option("ShowInterim", "True", "show_interim=on")

    with subtest("Esc while recording"):
        clear_document()
        c = count("1 candidate(s)")
        t = count("文字起こし中")
        idle = count("-> Idle")
        machine.succeed(f"ln -sf {jfk_head} /tmp/sstt-input.wav")
        n = count("aux: 録音中…")
        key_event("f8", True)
        wait_log("aux: 録音中…", n, "recording")
        machine.send_key("esc")
        wait_log("-> Idle", idle, "daemon back to Idle", 300)
        key_event("f8", False)
        machine.sleep(5)
        assert count("1 candidate(s)") == c
        assert count("文字起こし中") == t
        save()
        assert saved_text() == "", saved_text()

    with subtest("Esc while transcribing"):
        warm_worker()
        machine.succeed("pkill -STOP -f 'speech worker'")
        n = count("文字起こし中")
        c = count("1 candidate(s)")
        idle = count("-> Idle")
        ready = count("sstt-daemon: worker ready")
        aborted = count("aborting it")
        dictate(jfk_head, 2500)
        wait_log("aux: 文字起こし中…", n, "transcribing")
        machine.send_key("esc")
        wait_log("-> Idle", idle, "daemon back to Idle", 300)
        wait_log("sstt-daemon: worker ready", ready, "worker killed and started again", 300)
        assert count("aborting it") == aborted + 1, "the reading that the stopped worker held was not aborted at its deadline"
        machine.sleep(5)
        assert count("1 candidate(s)") == c
        save()
        assert saved_text() == "", saved_text()

    with subtest("the next dictation works after the worker is killed"):
        machine.succeed("pkill -KILL -f 'speech worker'")
        c = count("1 candidate(s)")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s)", c, "candidate shown after the worker was killed", 900)
        machine.send_key("esc")
        time.sleep(0.5)
        machine.send_key("1")
        time.sleep(0.5)
        save()
        assert saved_text().strip() == "1", saved_text()
        clear_document()

    with subtest("Esc while the candidate list is shown"):
        c = count("1 candidate(s)")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s)", c, "candidate list shown", 900)
        machine.send_key("esc")
        time.sleep(0.5)
        machine.send_key("1")
        time.sleep(0.5)
        save()
        assert saved_text().strip() == "1", saved_text()

    with subtest("Backspace on the inline candidate cancels like Esc"):
        clear_document()
        machine.send_chars("keep")
        save()
        assert saved_text().strip() == "keep", saved_text()
        c = count("1 candidate(s)")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s)", c, "candidate shown", 900)
        time.sleep(0.5)
        assert "fellow" in screen_text()
        machine.send_key("backspace")
        time.sleep(0.5)
        screen = screen_text()
        assert "fellow" not in screen, screen
        save()
        assert saved_text().strip() == "keep", saved_text()
        machine.send_chars("!")
        save()
        assert saved_text().strip() == "keep!", saved_text()

    with subtest("the inline candidate is not committed when focus leaves"):
        clear_document()
        c = count("1 candidate(s)")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s)", c, "candidate shown", 900)
        shell_eval("Main.overview.show()")
        machine.sleep(2)
        retry(focus_editor, 60)
        machine.sleep(2)
        screen = screen_text()
        assert "fellow" not in screen, screen
        save()
        assert saved_text() == "", saved_text()

    assert count("rewrite_on_selection=on") >= 1, "the switch is not on by default"
    set_rewrite_on_selection(False)

    with subtest("Esc on a candidate over a selection keeps the selection"):
        clear_document()
        machine.send_chars("keep")
        save()
        assert saved_text().strip() == "keep", saved_text()
        select_back(4)
        c = count("1 candidate(s)")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s)", c, "candidate shown", 900)
        time.sleep(0.5)
        machine.screenshot("selection-window")
        screen = screen_text()
        machine.log(f"screen text: {screen!r}")
        assert "fellow" in screen, screen
        machine.send_key("esc")
        time.sleep(0.5)
        save()
        assert saved_text().strip() == "keep", saved_text()

    with subtest("Backspace on a candidate over a selection keeps the selection"):
        select_back(4)
        c = count("1 candidate(s)")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s)", c, "candidate shown", 900)
        time.sleep(0.5)
        assert "fellow" in screen_text()
        machine.send_key("backspace")
        time.sleep(0.5)
        save()
        assert saved_text().strip() == "keep", saved_text()
        machine.send_chars("z")
        save()
        assert saved_text().strip() == "z", saved_text()
        clear_document()
        machine.send_chars("keep")
        save()

    with subtest("confirming a candidate over a selection replaces the selection"):
        select_back(4)
        c = count("1 candidate(s)")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s)", c, "candidate shown", 900)
        time.sleep(0.5)
        machine.send_key("1")
        time.sleep(0.5)
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert "fellow Americans" in text, text
        assert "keep" not in text, text

    set_rewrite_on_selection(True)

    with subtest("the daemon stops a recording at its limit when no release arrives"):
        clear_document()
        machine.succeed(f"ln -sf {jfk_head} /tmp/sstt-input.wav")
        n = count("aux: 録音中…")
        t = count("aux: 文字起こし中…")
        c = count("1 candidate(s)")
        d = count("the daemon ended the recording")
        key_event("f8", True)
        wait_log("aux: 録音中…", n, "recording")
        wait_log("the daemon ended the recording", d, "daemon ended the recording", 60)
        wait_log("aux: 文字起こし中…", t, "transcribing")
        wait_log("1 candidate(s)", c, "candidate shown", 900)
        machine.sleep(4)
        assert count("aux: 録音中…") == n + 1, "the held key started another recording"
        assert count("1 candidate(s)") == c + 1
        key_event("f8", False)
        time.sleep(0.5)
        machine.screenshot("daemon-limit")
        screen = screen_text()
        assert "fellow" in screen, screen
        machine.send_key("1")
        time.sleep(0.5)
        save()
        assert saved_text().count("fellow Americans") == 1, saved_text()

    with subtest("toggle: tap F8 to start, tap F8 again to stop, confirm the candidate"):
        clear_document()
        set_mode("Toggle")
        machine.succeed(f"ln -sf {jfk_head} /tmp/sstt-input.wav")
        n = count("aux: 録音中…")
        t = count("aux: 文字起こし中…")
        c = count("1 candidate(s)")
        machine.send_key("f8")
        wait_log("aux: 録音中…", n, "recording")
        machine.sleep(3)
        assert count("aux: 文字起こし中…") == t
        machine.send_key("f8")
        wait_log("aux: 文字起こし中…", t, "transcribing")
        wait_log("1 candidate(s)", c, "candidate shown", 900)
        time.sleep(0.5)
        screen = screen_text()
        assert "fellow" in screen, screen
        machine.send_key("1")
        time.sleep(0.5)
        save()
        assert "fellow Americans" in saved_text(), saved_text()

    with subtest("toggle: holding F8 past the auto-repeat delay does not stop the recording"):
        clear_document()
        machine.succeed(f"ln -sf {jfk_head} /tmp/sstt-input.wav")
        n = count("aux: 録音中…")
        t = count("aux: 文字起こし中…")
        c = count("1 candidate(s)")
        hold_f8(2500)
        wait_log("aux: 録音中…", n, "recording")
        machine.sleep(3)
        assert count("aux: 文字起こし中…") == t
        machine.send_key("f8")
        wait_log("aux: 文字起こし中…", t, "transcribing")
        wait_log("1 candidate(s)", c, "candidate shown", 900)
        machine.send_key("1")
        time.sleep(0.5)
        save()
        assert "fellow Americans" in saved_text(), saved_text()
        set_mode("TapOrHold")

    with subtest("the refined candidate arrives second; Space then Enter commits it"):
        clear_document()
        set_llm("ok")
        added = count("candidate added (total 2)")
        c = count("1 candidate(s)")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s)", c, "raw candidate shown", 900)
        wait_log("candidate added (total 2)", added, "refined candidate appended", 60)
        time.sleep(0.5)
        machine.screenshot("refined-inline")
        screen = screen_text()
        machine.log(f"screen text: {screen!r}")
        assert "fellow" in screen, screen
        assert "REFINED" not in screen, screen
        machine.send_key("spc")
        time.sleep(0.5)
        machine.screenshot("refined-window")
        screen = screen_text()
        machine.log(f"screen text: {screen!r}")
        assert "REFINED" in screen, screen
        machine.send_key("ret")
        time.sleep(0.5)
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert text.strip() == "REFINED fellow Americans", text

    with subtest("Space asks for the other transcription, which is appended and chosen; the state file holds no text"):
        clear_document()
        set_llm("ok")
        scores_file = "/home/alice/.local/state/sstt/scores.json"
        asked = transcriptions_asked()
        added = count("candidate added (total 2)")
        mock_added = count("candidate added (total 3)")
        c = count("1 candidate(s)")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s)", c, "raw candidate shown", 900)
        wait_log("candidate added (total 2)", added, "refined candidate appended", 60)
        assert transcriptions_asked() == asked, "the other transcription ran before Space"
        from_mock = count("from mock")
        machine.send_key("spc")
        wait_log("candidate added (total 3)", mock_added, "the other transcription appended", 60)
        wait_log("from mock", from_mock, "the candidate from mock labelled", 30)
        assert count("from qwen") > 0, "the candidate from qwen was not labelled"
        assert transcriptions_asked() == asked + 1, "Space did not ask for exactly one more transcription"
        machine.send_key("spc")
        time.sleep(0.5)
        machine.send_key("ret")
        time.sleep(0.5)
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert text.strip() == "ZQMOCKSTT other words", text
        machine.wait_until_succeeds(f"grep -q mock {scores_file}", timeout=30)
        raw = machine.succeed(f"cat {scores_file}")
        machine.log(f"scores.json: {raw}")
        scores = json.loads(raw)
        assert "mock" in scores and scores["mock"]["score"] >= 1, scores
        for name, entry in scores.items():
            assert name in ("qwen", "mock"), scores
            assert sorted(entry) == ["last_chosen", "score"], scores
        for secret in ["ZQMOCKSTT", "fellow", "REFINED", "Americans"]:
            assert secret not in raw, secret

    def candidate_walk(keys, expect):
        clear_document()
        set_llm("ok")
        added = count("candidate added (total 2)")
        mock_added = count("candidate added (total 3)")
        c = count("1 candidate(s)")
        from_mock = count("from mock")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s)", c, "raw candidate shown", 900)
        wait_log("candidate added (total 2)", added, "refined candidate appended", 60)
        machine.send_key("spc")
        wait_log("candidate added (total 3)", mock_added, "the other transcription appended", 60)
        wait_log("from mock", from_mock, "the candidate from mock labelled", 30)
        for key in keys:
            machine.send_key(key)
            time.sleep(0.3)
        machine.send_key("ret")
        time.sleep(0.5)
        save()
        text = saved_text().strip()
        machine.log(f"{keys}: {text!r}")
        if expect == "raw":
            assert "fellow" in text and "REFINED" not in text and "ZQMOCKSTT" not in text, (keys, text)
        else:
            assert text == expect, (keys, text)

    # The list is raw, REFINED, ZQMOCKSTT and Space has just moved to REFINED.
    mock = "ZQMOCKSTT other words"
    with subtest("Down and Ctrl+N move to the next candidate, Up and Ctrl+P to the previous one"):
        candidate_walk(["down"], mock)
        candidate_walk(["ctrl-n"], mock)
        candidate_walk(["up"], "raw")
        candidate_walk(["ctrl-p"], "raw")
        candidate_walk(["tab", "shift-tab", "tab"], mock)

    with subtest("the list wraps from the last candidate to the first and back"):
        candidate_walk(["down", "down"], "raw")
        candidate_walk(["up", "up"], mock)

    with subtest("with WrapCandidates off the list stops at both ends"):
        set_option("WrapCandidates", "False", "wrap=off")
        try:
            candidate_walk(["down", "down", "down"], mock)
            candidate_walk(["up", "up", "up"], "raw")
        finally:
            set_option("WrapCandidates", "True", "wrap=on")

    with subtest("Up and Down reach the editor when no candidate is shown"):
        clear_document()
        machine.send_key("a")
        machine.send_key("ret")
        machine.send_key("b")
        machine.send_key("up")
        machine.send_key("x")
        machine.send_key("down")
        machine.send_key("y")
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert text.rstrip("\n") == "ax\nby", text
        clear_document()

    with subtest("Enter before the refinement arrives commits the raw transcript"):
        clear_document()
        set_llm("delay")
        added = count("candidate added")
        requests = len(mock_requests().splitlines())
        c = count("1 candidate(s)")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s)", c, "raw candidate shown", 900)
        machine.send_key("ret")
        time.sleep(0.5)
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert "fellow Americans" in text and "REFINED" not in text, text
        machine.sleep(7)
        assert len(mock_requests().splitlines()) == requests + 1
        assert count("candidate added") == added
        save()
        assert saved_text() == text, saved_text()

    with subtest("a stalled reply times out and the raw transcript still commits"):
        clear_document()
        set_llm("stall")
        failed = count("refinement failed: timed out")
        failed = failed + count("refinement failed: no first token")
        c = count("1 candidate(s)")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s)", c, "raw candidate shown", 900)
        machine.wait_until_succeeds(
            f"test $(journalctl _UID={UID} --no-pager -o cat | grep -cE 'refinement failed: (timed out|no first token)') -gt {failed}",
            timeout=60,
        )
        machine.screenshot("stalled")
        machine.send_key("ret")
        time.sleep(0.5)
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert "fellow Americans" in text and "REFINED" not in text, text

    with subtest("an error reply leaves the raw transcript confirmable"):
        clear_document()
        set_llm("error")
        failed = count("refinement failed: llm returned 500")
        c = count("1 candidate(s)")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s)", c, "raw candidate shown", 900)
        wait_log("refinement failed: llm returned 500", failed, "refinement failed", 60)
        machine.send_key("ret")
        time.sleep(0.5)
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert "fellow Americans" in text and "REFINED" not in text, text

    with subtest("the mock receives the text before the cursor, and the logs do not"):
        clear_document()
        machine.send_chars("Before zzz.")
        time.sleep(0.5)
        set_llm("ok")
        requests = len(mock_requests().splitlines())
        added = count("candidate added (total 2)")
        c = count("1 candidate(s)")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s)", c, "raw candidate shown", 900)
        wait_log("candidate added (total 2)", added, "refined candidate appended", 60)
        sent = [json.loads(line) for line in mock_requests().splitlines()][requests:]
        assert len(sent) == 1, sent
        body = sent[0]
        machine.log(f"request fields: {sorted(body)}")
        user = body["messages"][1]["content"]
        assert "<before>Before zzz.</before>" in user, user
        assert "<after></after>" in user, user
        assert body["temperature"] == 0 and body["stream"] is True, body
        assert "Before zzz" not in journal()
        machine.send_key("ret")
        time.sleep(0.5)

    with subtest("a forged Candidates from another process is ignored"):
        clear_document()
        set_llm("error")
        forge = (
            "for id in $(seq 1 300); do"
            " gdbus emit --session --object-path /dev/sstt/Daemon1"
            " --signal dev.sstt.Daemon1.Candidates \"uint64 $id\" \"[('FORGED', 'x')]\"; done"
        )
        machine.succeed("cat > /tmp/forge.sh <<'EOF'\n" + forge + "\nEOF")
        warm_worker()
        machine.succeed("pkill -STOP -f 'speech worker'")
        n = count("文字起こし中")
        c = count("1 candidate(s)")
        dictate(jfk_head, 1000)
        wait_log("aux: 文字起こし中…", n, "transcribing")
        machine.succeed(as_alice("sh /tmp/forge.sh"))
        machine.sleep(2)
        assert count("1 candidate(s)") == c, "a forged candidate was accepted"
        assert "FORGED" not in screen_text()
        machine.succeed("pkill -CONT -f 'speech worker'")
        wait_log("1 candidate(s)", c, "genuine candidate shown", 900)
        added = count("candidate added")
        machine.succeed(as_alice("sh /tmp/forge.sh"))
        machine.sleep(2)
        assert count("candidate added") == added, "a forged candidate was appended"
        screen = screen_text()
        assert "fellow" in screen and "FORGED" not in screen, screen
        machine.send_key("ret")
        time.sleep(0.5)
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert "fellow Americans" in text and "FORGED" not in text, text


    with subtest("the rewrite hotkey over a selection replaces it with the mock's rewrite"):
        clear_document()
        machine.send_chars("alpha Quartz zebra beta")
        set_llm("ok")
        select_inside(5, 12)
        requests = len(mock_requests().splitlines())
        edge = count("the selection touches an end")
        c = count("1 candidate(s)")
        dictate(jfk_head, 800, "f9")
        wait_log("1 candidate(s)", c, "rewrite candidate shown", 900)
        time.sleep(0.5)
        machine.screenshot("rewrite-window")
        screen = screen_text()
        machine.log(f"screen text: {screen!r}")
        assert "fellow" in screen, screen
        assert "Quartz" in screen, screen
        assert count("the selection touches an end") == edge
        machine.send_key("ret")
        time.sleep(0.5)
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert text.strip() == "alpha ZQREWRITE beta", text
        sent = rewrites_sent(requests)
        assert len(sent) == 1, sent
        body = sent[0]
        user = body["messages"][-1]["content"]
        assert "<selection>Quartz zebra</selection>" in user, user
        assert "<instruction>" in user and "fellow" in user, user
        assert body["model"] == "mock-rewrite", body
        assert body["temperature"] == 0 and body["stream"] is True, body

    with subtest("a selection touching the end of the text is warned about"):
        clear_document()
        machine.send_chars("Quartz zebra")
        select_back(12)
        edge = count("the selection touches an end")
        c = count("1 candidate(s)")
        dictate(jfk_head, 800, "f9")
        wait_log("1 candidate(s)", c, "rewrite candidate shown", 900)
        time.sleep(0.5)
        machine.screenshot("rewrite-edge")
        assert count("the selection touches an end") == edge + 1
        machine.send_key("ret")
        time.sleep(0.5)
        save()
        assert saved_text().strip() == "ZQREWRITE", saved_text()

    with subtest("Esc on a rewrite leaves the selection"):
        clear_document()
        machine.send_chars("keep me")
        select_back(7)
        c = count("1 candidate(s)")
        dictate(jfk_head, 800, "f9")
        wait_log("1 candidate(s)", c, "rewrite candidate shown", 900)
        machine.send_key("esc")
        time.sleep(0.5)
        save()
        assert saved_text().strip() == "keep me", saved_text()
        machine.send_chars("X")
        time.sleep(0.5)
        save()
        assert saved_text().strip() == "X", saved_text()

    with subtest("the dictation hotkey over a selection rewrites while the switch is on"):
        clear_document()
        machine.send_chars("Quartz zebra")
        select_back(12)
        requests = len(mock_requests().splitlines())
        c = count("1 candidate(s)")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s)", c, "rewrite candidate shown", 900)
        time.sleep(0.5)
        machine.screenshot("rewrite-by-dictation-hotkey")
        machine.send_key("ret")
        time.sleep(0.5)
        save()
        assert saved_text().strip() == "ZQREWRITE", saved_text()
        assert len(rewrites_sent(requests)) == 1

    with subtest("the dictation hotkey over a selection dictates while the switch is off"):
        set_rewrite_on_selection(False)
        clear_document()
        machine.send_chars("Quartz zebra")
        select_back(12)
        requests = len(mock_requests().splitlines())
        c = count("1 candidate(s)")
        added = count("candidate added (total 2)")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s)", c, "dictation candidate shown", 900)
        wait_log("candidate added (total 2)", added, "refined candidate appended", 60)
        time.sleep(0.5)
        screen = screen_text()
        assert "fellow" in screen and "ZQREWRITE" not in screen, screen
        machine.send_key("ret")
        time.sleep(0.5)
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert "fellow Americans" in text and "ZQREWRITE" not in text, text
        assert len(rewrites_sent(requests)) == 0
        clear_document()
        machine.send_chars("Quartz zebra")
        select_back(12)
        c = count("1 candidate(s)")
        dictate(jfk_head, 800, "f9")
        wait_log("1 candidate(s)", c, "rewrite by its own hotkey with the switch off", 900)
        machine.send_key("esc")
        time.sleep(0.5)
        set_rewrite_on_selection(True)

    with subtest("the rewrite hotkey without a selection starts nothing"):
        clear_document()
        machine.send_chars("abc")
        time.sleep(0.5)
        shown = count("aux: 書き換えるには")
        recording = count("aux: 録音中…")
        started = count("-> Recording")
        hold_f8(800, "f9")
        wait_log("aux: 書き換えるには", shown, "rewrite refused without a selection")
        time.sleep(0.5)
        machine.screenshot("rewrite-no-selection")
        assert count("aux: 録音中…") == recording
        assert count("-> Recording") == started
        assert count("aux: 書き換えるには") == shown + 1
        save()
        assert saved_text().strip() == "abc", saved_text()

    for how, select, chosen, result in [
        ("a drag", lambda: drag_over("Quartz"), "Quartz", "alpha ZQREWRITE zebra beta"),
        ("a double-click", lambda: click_on("Quartz", 2), "Quartz", "alpha ZQREWRITE zebra beta"),
        ("Ctrl+A", lambda: machine.send_key("ctrl-a"), "alpha Quartz zebra beta", "ZQREWRITE"),
    ]:
        with subtest(f"a selection made by {how} after a reported one is read from PRIMARY and rewritten"):
            clear_document()
            set_llm("ok")
            machine.send_chars("alpha Quartz zebra beta")
            select_back(4)
            select()
            time.sleep(0.5)
            machine.screenshot("primary-selection")
            requests = len(mock_requests().splitlines())
            taken = count("selection taken from PRIMARY")
            c = count("1 candidate(s), window")
            dictate(jfk_head, 800, "f9")
            wait_log("1 candidate(s), window", c, f"rewrite over {how}", 900)
            assert count("selection taken from PRIMARY") > taken
            machine.send_key("ret")
            time.sleep(0.5)
            save()
            assert saved_text().strip() == result, saved_text()
            sent = rewrites_sent(requests)
            assert len(sent) == 1 and f"<selection>{chosen}</selection>" in sent[0]["messages"][-1]["content"], sent

    with subtest("a click while a rewrite over a drag waits for the LLM refuses the commit"):
        clear_document()
        machine.send_chars("alpha Quartz zebra beta")
        time.sleep(0.5)
        machine.send_key("end")
        set_llm("delay")
        drag_over("Quartz")
        time.sleep(0.5)
        heard = count("instruction heard")
        c = count("1 candidate(s), window")
        refused = count("the selection changed; nothing committed")
        dictate(jfk_head, 800, "f9")
        wait_log("instruction heard", heard, "rewrite instruction heard", 900)
        click_on("beta")
        wait_log("1 candidate(s), window", c, "rewrite candidate after the click", 60)
        machine.send_key("ret")
        wait_log("the selection changed; nothing committed", refused, "commit refused", 30)
        time.sleep(0.5)
        save()
        assert saved_text().strip() == "alpha Quartz zebra beta", saved_text()
        set_llm("ok")

    with subtest("a Ctrl+A selection over 1024 bytes is read whole from PRIMARY"):
        clear_document()
        machine.send_chars("0123456789 abcdefghijklmnopqrstuvwxyz 0123456789 ABCDEFGHIJKLMNOPQRSTUVWXYZ 0123456789\n")
        for _ in range(4):
            machine.send_key("ctrl-a")
            machine.send_key("ctrl-c")
            machine.send_key("ctrl-end")
            machine.send_key("ctrl-v")
            time.sleep(0.5)
        save()
        text = saved_text()
        assert len(text.encode()) > 1024, len(text.encode())
        machine.send_key("ctrl-a")
        time.sleep(0.5)
        requests = len(mock_requests().splitlines())
        c = count("1 candidate(s), window")
        dictate(jfk_head, 800, "f9")
        wait_log("1 candidate(s), window", c, "rewrite over a large selection", 900)
        sent = rewrites_sent(requests)
        assert len(sent) == 1, sent
        got = re.findall(r"<selection>(.*?)</selection>", sent[0]["messages"][-1]["content"], re.S)
        assert got and got[0].strip() == text.strip(), got
        machine.send_key("esc")
        time.sleep(0.5)
        save()
        assert saved_text() == text, saved_text()

    with subtest("a drag adjusted with Shift+arrow is reported and rewritten"):
        clear_document()
        machine.send_chars("alpha Quartz zebra beta")
        time.sleep(0.5)
        machine.send_key("end")
        set_llm("ok")
        drag_over("zebra")
        machine.send_key("shift-left")
        time.sleep(0.5)
        requests = len(mock_requests().splitlines())
        c = count("1 candidate(s), window")
        dictate(jfk_head, 800, "f9")
        wait_log("1 candidate(s), window", c, "rewrite over the adjusted drag", 900)
        machine.send_key("ret")
        time.sleep(0.5)
        save()
        assert saved_text().strip() == "alpha Quartz ZQREWRITEa beta", saved_text()
        sent = rewrites_sent(requests)
        assert len(sent) == 1 and "<selection>zebr</selection>" in sent[0]["messages"][-1]["content"], sent

    with subtest("a click after a drag dictates at the click instead of rewriting the dragged text"):
        clear_document()
        machine.send_chars("alpha Quartz zebra beta")
        time.sleep(0.5)
        machine.send_key("end")
        set_llm("ok")
        drag_over("Quartz")
        click_on("beta")
        time.sleep(0.5)
        rewrites = recordings_started("Rewrite")
        dictations = recordings_started("Dictate")
        c = count("1 candidate(s)")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s)", c, "candidate after the click", 900)
        assert recordings_started("Rewrite") == rewrites, "the dragged text was taken as the selection"
        assert recordings_started("Dictate") == dictations + 1
        machine.send_key("ret")
        time.sleep(0.5)
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert text.startswith("alpha Quartz zebra b") and "fellow" in text, text

    with subtest("a failed rewrite is reported and the selection is left alone"):
        clear_document()
        machine.send_chars("Quartz zebra")
        select_back(12)
        set_llm("error")
        failed = count("failed: llm returned 500")
        dictate(jfk_head, 800, "f9")
        wait_log("failed: llm returned 500", failed, "rewrite failed", 900)
        time.sleep(0.5)
        machine.screenshot("rewrite-failed")
        save()
        assert saved_text().strip() == "Quartz zebra", saved_text()
        machine.send_chars("Y")
        time.sleep(0.5)
        save()
        assert saved_text().strip() == "Y", saved_text()

    with subtest("a long multi-line result shows its head in the window and commits in full"):
        clear_document()
        machine.send_chars("Quartz zebra")
        select_back(12)
        set_llm("long")
        c = count("1 candidate(s)")
        dictate(jfk_head, 800, "f9")
        wait_log("1 candidate(s)", c, "long rewrite shown", 900)
        time.sleep(0.5)
        machine.screenshot("rewrite-long")
        screen = screen_text()
        machine.log(f"screen text: {screen!r}")
        assert "ZQTAIL" not in screen, screen
        machine.send_key("ret")
        time.sleep(0.5)
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert text.startswith("ZQLONG 0123456789 ") and text.rstrip().endswith("\nZQTAIL"), text

    with subtest("F8 on a shown candidate commits it and starts the next recording"):
        clear_document()
        set_llm("error")
        c = count("1 candidate(s)")
        dictate(jfk, 800)
        wait_log("1 candidate(s)", c, "first candidate shown", 900)
        time.sleep(0.5)
        machine.succeed(f"ln -sf {jfk_head} /tmp/sstt-input.wav")
        n = count("aux: 録音中…")
        hold_f8(800)
        wait_log("aux: 録音中…", n, "the chained recording started")
        wait_log("1 candidate(s)", c + 1, "second candidate shown", 900)
        time.sleep(0.5)
        machine.send_key("ret")
        time.sleep(0.5)
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert text.count("fellow Americans") == 2 and "country" in text, text
        assert text.rfind("fellow Americans") > text.index("country"), text

    with subtest("F8 on a candidate while the refinement is stalled chains and drops the stalled one"):
        clear_document()
        set_llm("stall")
        added = count("candidate added")
        c = count("1 candidate(s)")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s)", c, "first candidate shown", 900)
        machine.succeed(f"ln -sf {jfk_head} /tmp/sstt-input.wav")
        set_llm("error")
        n = count("aux: 録音中…")
        hold_f8(800)
        wait_log("aux: 録音中…", n, "the chained recording started")
        wait_log("1 candidate(s)", c + 1, "second candidate shown", 900)
        machine.sleep(2)
        machine.send_key("ret")
        time.sleep(0.5)
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert text.count("fellow Americans") == 2 and "REFINED" not in text, text
        assert count("candidate added") == added

    with subtest("a late refinement of the old session is not added after chaining"):
        clear_document()
        set_llm("delay")
        added = count("candidate added")
        c = count("1 candidate(s)")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s)", c, "first candidate shown", 900)
        set_llm("error")
        n = count("aux: 録音中…")
        hold_f8(800)
        wait_log("aux: 録音中…", n, "the chained recording started")
        wait_log("1 candidate(s)", c + 1, "second candidate shown", 900)
        machine.sleep(7)
        assert count("candidate added") == added
        machine.send_key("ret")
        time.sleep(0.5)
        save()
        text = saved_text()
        assert text.count("fellow Americans") == 2 and "REFINED" not in text, text

    with subtest("F8 on a candidate over a selection replaces it and starts a dictation, not a rewrite"):
        clear_document()
        set_llm("error")
        machine.send_chars("Quartz zebra")
        select_back(12)
        set_rewrite_on_selection(False)
        c = count("1 candidate(s)")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s)", c, "candidate shown over the selection", 900)
        set_rewrite_on_selection(True)
        rewrites = recordings_started("Rewrite")
        dictations = recordings_started("Dictate")
        n = count("aux: 録音中…")
        hold_f8(800)
        wait_log("aux: 録音中…", n, "the chained recording started")
        wait_log("1 candidate(s)", c + 1, "second candidate shown", 900)
        assert recordings_started("Rewrite") == rewrites, "the stale selection started a rewrite"
        assert recordings_started("Dictate") == dictations + 1
        machine.send_key("ret")
        time.sleep(0.5)
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert "Quartz" not in text and "zebra" not in text, text
        assert text.count("fellow Americans") == 2, text

    with subtest("the rewrite hotkey on a shown candidate commits it, then refuses without a selection"):
        clear_document()
        c = count("1 candidate(s)")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s)", c, "candidate shown", 900)
        shown = count("aux: 書き換えるには")
        started = count("-> Recording")
        hold_f8(800, "f9")
        wait_log("aux: 書き換えるには", shown, "rewrite refused without a selection")
        assert count("-> Recording") == started
        machine.sleep(2)
        save()
        assert saved_text().count("fellow Americans") == 1, saved_text()

    with subtest("TapOrHold: a short tap keeps recording and the next tap stops it"):
        clear_document()
        set_tap_milliseconds(500)
        machine.succeed(f"ln -sf {jfk_head} /tmp/sstt-input.wav")
        n = count("aux: 録音中…")
        t = count("aux: 文字起こし中…")
        c = count("1 candidate(s)")
        hold_f8(100)
        wait_log("aux: 録音中…", n, "recording")
        machine.sleep(3)
        assert count("aux: 文字起こし中…") == t
        hold_f8(100)
        wait_log("aux: 文字起こし中…", t, "transcribing")
        wait_log("1 candidate(s)", c, "candidate shown", 900)
        machine.send_key("ret")
        time.sleep(0.5)
        save()
        assert "fellow Americans" in saved_text(), saved_text()

    with subtest("TapOrHold: a long hold stops at the release"):
        clear_document()
        n = count("aux: 録音中…")
        t = count("aux: 文字起こし中…")
        c = count("1 candidate(s)")
        hold_f8(2500)
        wait_log("aux: 録音中…", n, "recording")
        wait_log("aux: 文字起こし中…", t, "transcribing after the release")
        wait_log("1 candidate(s)", c, "candidate shown", 900)
        machine.send_key("ret")
        time.sleep(0.5)
        save()
        assert "fellow Americans" in saved_text(), saved_text()

    with subtest("TapOrHold: holding F8 past the daemon limit chains nothing"):
        clear_document()
        n = count("aux: 録音中…")
        c = count("1 candidate(s)")
        key_event("f8", True)
        wait_log("aux: 録音中…", n, "recording")
        wait_log("1 candidate(s)", c, "candidate shown", 900)
        machine.sleep(4)
        assert count("aux: 録音中…") == n + 1
        key_event("f8", False)
        machine.send_key("ret")
        time.sleep(0.5)
        save()
        assert saved_text().count("fellow Americans") == 1, saved_text()

    with subtest("PushToTalk: the same short tap stops the recording"):
        set_mode("PushToTalk")
        machine.succeed(f"ln -sf {jfk_head} /tmp/sstt-input.wav")
        n = count("aux: 録音中…")
        t = count("aux: 文字起こし中…")
        hold_f8(100)
        wait_log("aux: 録音中…", n, "recording")
        wait_log("aux: 文字起こし中…", t, "transcribing right after the tap")
        time.sleep(0.5)
        machine.send_key("esc")
        machine.sleep(5)
        clear_document()
        set_mode("TapOrHold")

    with subtest("a drag in the editor is not taken as a selection in another app"):
        clear_document()
        machine.send_chars("alpha Quartz zebra beta")
        time.sleep(0.5)
        drag_over("Quartz")
        time.sleep(0.5)
        machine.succeed(as_alice("WAYLAND_DISPLAY=wayland-0 setsid foot >/dev/null 2>&1 &"))
        retry(lambda _: "alice@machine" in titles(), 60)
        activate("alice@machine")
        shown = count("aux: 書き換えるには")
        started = count("-> Recording")
        hold_f8(800, "f9")
        wait_log("aux: 書き換えるには", shown, "rewrite refused in foot", 30)
        wait_released()
        assert count("-> Recording") == started
        machine.succeed(as_alice("pkill -x foot"))
        retry(lambda _: "alice@machine" not in titles(), 60)
        retry(focus_editor, 120)
        machine.sleep(2)

    with subtest("a selection in another app is not taken as this app's selection"):
        clear_document()
        set_llm("ok")
        set_rewrite_on_selection(True)
        machine.send_chars("Quartz zebra")
        select_back(12)
        machine.succeed(as_alice("WAYLAND_DISPLAY=wayland-0 setsid foot >/dev/null 2>&1 &"))
        retry(lambda _: "alice@machine" in titles(), 60)
        activate("alice@machine")
        requests = len(mock_requests().splitlines())
        rewrites = recordings_started("Rewrite")
        dictations = recordings_started("Dictate")
        c = count("1 candidate(s), inline")
        added = count("candidate added (total 2)")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s), inline", c, "inline candidate in the second app", 240)
        wait_log("candidate added (total 2)", added, "refined candidate appended", 60)
        assert recordings_started("Rewrite") == rewrites, "the other app's selection started a rewrite"
        assert recordings_started("Dictate") == dictations + 1
        assert len(rewrites_sent(requests)) == 0
        sent = dictations_sent(requests)
        assert len(sent) == 1, sent
        user = sent[0]["messages"][-1]["content"]
        machine.log(f"request: {user!r}")
        assert "Quartz" not in user and "zebra" not in user, user
        machine.send_key("ret")
        time.sleep(0.5)
        machine.screenshot("second-app")
        machine.succeed(as_alice("pkill -x foot"))
        retry(lambda _: "alice@machine" not in titles(), 60)
        retry(focus_editor, 120)
        machine.sleep(2)

    with subtest("back in the app that holds the selection, it is still taken"):
        c = count("1 candidate(s), window")
        rewrites = recordings_started("Rewrite")
        dictate(jfk_head, 800)
        wait_log("1 candidate(s), window", c, "rewrite window shown", 900)
        assert recordings_started("Rewrite") == rewrites + 1
        machine.send_key("esc")
        time.sleep(0.5)

    with subtest("in FeatherPad a drag is rewritten, and a click after a drag refuses the rewrite"):
        clear_document()
        set_llm("ok")
        machine.succeed(as_alice("WAYLAND_DISPLAY=wayland-0 setsid featherpad >/dev/null 2>&1 &"))
        retry(lambda _: "Untitled" in titles(), 90)
        activate("Untitled")
        machine.send_chars("alpha Quartz zebra beta")
        time.sleep(0.5)
        drag_over("Quartz")
        time.sleep(0.5)
        requests = len(mock_requests().splitlines())
        c = count("1 candidate(s), window")
        dictate(jfk_head, 800, "f9")
        wait_log("1 candidate(s), window", c, "rewrite over a drag in FeatherPad", 900)
        sent = rewrites_sent(requests)
        assert len(sent) == 1 and "<selection>Quartz</selection>" in sent[0]["messages"][-1]["content"], sent
        machine.send_key("esc")
        # OCR misses the highlighted word, so the selection is dropped before the next drag.
        machine.send_key("end")
        time.sleep(0.5)
        # Qt keeps the dragged text in PRIMARY after a click removes the selection.
        drag_over("Quartz")
        click_on("beta")
        time.sleep(0.5)
        shown = count("aux: 書き換えるには")
        started = count("-> Recording")
        hold_f8(800, "f9")
        retry(lambda _: count("aux: 書き換えるには") > shown or count("-> Recording") > started, 30)
        assert count("-> Recording") == started, "the stale PRIMARY from the drag was rewritten after the click"
        assert count("aux: 書き換えるには") > shown
        machine.succeed(as_alice("pkill -f featherpad"))
        retry(lambda _: "Untitled" not in titles(), 60)
        retry(focus_editor, 120)
        machine.sleep(2)

    # GTK3 reports surrounding text without the selection bounds, so these selections come from PRIMARY.
    TEXT = "alpha Quartz zebra beta"
    GEDIT = "/home/alice/gedit.txt"

    def open_app(launch, title):
        machine.succeed(as_alice(f"WAYLAND_DISPLAY=wayland-0 setsid {launch} >/dev/null 2>&1 &"))
        retry(lambda _: title in titles(), 120)
        activate(title)

    def rewrite_over(select):
        """Type TEXT, select with select(), press F9; return the selection the mock got, or None if refused."""
        machine.send_key("ctrl-a")
        machine.send_key("delete")
        machine.send_chars(TEXT)
        time.sleep(0.5)
        select()
        time.sleep(0.5)
        requests = len(mock_requests().splitlines())
        shown = count("1 candidate(s), window")
        # Each refusal for a slow PRIMARY shows the aux message too, so those are taken out of the count.
        refused = count("aux: 書き換えるには") - count(PRIMARY_SLOW)
        hold_until(
            800,
            "f9",
            lambda: count("1 candidate(s), window") > shown
            or count("aux: 書き換えるには") - count(PRIMARY_SLOW) > refused,
        )
        sent = rewrites_sent(requests)
        if not sent:
            return None
        return re.findall(r"<selection>(.*?)</selection>", sent[0]["messages"][-1]["content"], re.S)[0]

    def confirm():
        changed = count("the selection changed; nothing committed")
        machine.send_key("ret")
        time.sleep(0.5)
        assert count("the selection changed; nothing committed") == changed, "the commit was refused"

    def refused(chosen, what):
        if chosen is not None:
            machine.send_key("esc")
            time.sleep(0.5)
        assert chosen is None, f"{what}: {chosen!r} was taken as the selection"

    def drag_then_click():
        left, top, width, height = word_box("Quartz")
        drag(left + 2, top + height // 2, left + width - 1, top + height // 2)
        time.sleep(0.5)
        click(left + 4 * width, top + height // 2)

    def deselect():
        select_back(4)
        machine.send_key("right")

    set_llm("ok")
    machine.succeed(f"su - alice -c 'touch {GEDIT}'")
    open_app(f"gedit {GEDIT}", "gedit.txt")
    for how, select, chosen, result in [
        ("Shift+Left", lambda: select_back(4), "beta", "alpha Quartz zebra ZQREWRITE"),
        ("Ctrl+A", lambda: machine.send_key("ctrl-a"), TEXT, "ZQREWRITE"),
    ]:
        with subtest(f"in gedit a selection made by {how} is rewritten"):
            got = rewrite_over(select)
            assert got == chosen, got
            confirm()
            save(GEDIT, clean=False)
            assert saved_text(GEDIT).strip() == result, saved_text(GEDIT)

    with subtest("in gedit a click after a drag refuses the rewrite"):
        # gedit keeps PRIMARY but stops offering the dragged text, and no change is announced.
        refused(rewrite_over(drag_then_click), "after the click")
        save(GEDIT, clean=False)
        assert saved_text(GEDIT).strip() == TEXT, saved_text(GEDIT)
    machine.succeed(as_alice("pkill -f gedit"))
    retry(lambda _: "gedit.txt" not in titles(), 60)

    machine.succeed(
        "cat > /tmp/sstt.html <<'EOF'\n<title>sstt page</title>"
        '<textarea autofocus style="width:90%;height:300px;font-size:36px;font-family:monospace"></textarea>\nEOF'
    )
    open_app("firefox --new-window file:///tmp/sstt.html", "sstt page")
    click(400, 250)
    for how, select, chosen in [
        ("a drag", lambda: drag_over("Quartz"), "Quartz"),
        ("Shift+Left", lambda: select_back(4), "beta"),
        ("Ctrl+A", lambda: machine.send_key("ctrl-a"), TEXT),
    ]:
        with subtest(f"in Firefox a selection made by {how} is rewritten"):
            got = rewrite_over(select)
            assert got == chosen, got
            confirm()

    with subtest("in Firefox a selection removed with Right refuses the rewrite"):
        refused(rewrite_over(deselect), "after Right")
    machine.succeed(as_alice("pkill -f firefox"))
    retry(lambda _: "sstt page" not in titles(), 60)
    retry(focus_editor, 120)
    machine.sleep(2)

    with subtest("the mock got the selection and the instruction, and the journal holds neither"):
        sent = [json.loads(line) for line in mock_requests().splitlines()]
        models = {
            "<instruction>" in b["messages"][-1]["content"]: set() for b in sent
        }
        for b in sent:
            models["<instruction>" in b["messages"][-1]["content"]].add(b["model"])
        machine.log(f"models by rewrite: {models}")
        assert models == {True: {"mock-rewrite"}, False: {"mock"}}, models
        j = journal()
        for secret in ["Quartz", "zebra", "fellow", "ZQMOCKSTT", "ZQREWRITE", "ZQLONG", "ZQTAIL", "keep me"]:
            assert secret not in j, secret

    machine.log("daemon and fcitx5 journal:\n" + journal())
except Exception:
    machine.screenshot("failure")
    machine.log("daemon and fcitx5 journal:\n" + machine.execute(f"journalctl _UID={UID} --no-pager -o cat")[1])
    machine.log("Text Editor's output:\n" + machine.execute(f"tail -n 300 {EDITOR_LOG}")[1])
    raise
