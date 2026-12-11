import json
from typing import Any

UID = machine.succeed("id -u alice").strip()
BUS = f"DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/{UID}/bus XDG_RUNTIME_DIR=/run/user/{UID}"
OUT = "/home/alice/out.txt"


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


def hold_f8(ms):
    machine.send_monitor_command(f"sendkey f8 {ms}")


def wait_log(pattern, before, what, timeout=60):
    machine.wait_until_succeeds(
        f"test $(journalctl _UID={UID} --no-pager -o cat | grep -cF -- '{pattern}') -gt {before}",
        timeout=timeout,
    )
    machine.log(f"saw: {what}")


def save():
    machine.send_key("ctrl-s")
    machine.sleep(2)


def shell_eval(js):
    machine.succeed("cat > /tmp/shell.js <<'EOF'\n" + js + "\nEOF")
    return machine.succeed(
        as_alice(
            'gdbus call --session -d org.gnome.Shell -o /org/gnome/Shell -m org.gnome.Shell.Eval "$(cat /tmp/shell.js)"'
        )
    )


def saved_text():
    return machine.succeed(f"cat {OUT}")


def clear_document():
    machine.send_key("ctrl-a")
    machine.send_key("delete")
    save()
    assert saved_text() == "", saved_text()


def select_back(n):
    machine.send_key("end")
    for _ in range(n):
        machine.send_key("shift-left")
    machine.sleep(1)


def set_mode(mode):
    n = count(f"config: mode={mode}")
    machine.succeed(
        "cat > /tmp/set-mode.sh <<'EOF'\n"
        "gdbus call --session -d org.fcitx.Fcitx5 -o /controller"
        " -m org.fcitx.Fcitx.Controller1.SetConfig"
        ' "fcitx://config/addon/sstt" "<{\'Mode\': <\'$1\'>}>"\n'
        "EOF"
    )
    machine.succeed(as_alice(f"sh /tmp/set-mode.sh {mode}"))
    wait_log(f"config: mode={mode}", n, f"mode {mode}", 30)
    conf = machine.succeed("cat /home/alice/.config/fcitx5/conf/sstt.conf")
    machine.log(f"sstt.conf: {conf!r}")
    assert ("\nMode=Toggle" in "\n" + conf) == (mode == "Toggle"), conf


def dictate(wav, hold_ms=1500):
    machine.succeed(f"ln -sf {wav} /tmp/sstt-input.wav")
    n = count("aux: 録音中…")
    hold_f8(hold_ms)
    wait_log("aux: 録音中…", n, "recording")
    return n


def set_llm(mode):
    machine.succeed(f"echo {mode} > /tmp/mock-mode")


def mock_requests():
    return machine.succeed("cat /tmp/mock-requests.jsonl 2>/dev/null || true")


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
    machine.wait_until_succeeds(
        "journalctl _UID=" + UID + " --no-pager -o cat | grep -F 'sstt-daemon: worker ready'",
        timeout=300,
    )

    machine.succeed(f"su - alice -c 'touch {OUT}'")
    machine.succeed(as_alice(f"WAYLAND_DISPLAY=wayland-0 setsid gnome-text-editor {OUT} >/dev/null 2>&1 &"))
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
        dictate(jfk, 1500)
        wait_log("1 candidate(s)", c, "candidate shown", 900)
        machine.sleep(1)
        machine.screenshot("inline")
        screen = machine.get_screen_text()
        machine.log(f"screen text: {screen!r}")
        assert "fellow" in screen, screen
        machine.send_key("1")
        machine.sleep(1)
        machine.screenshot("committed")
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert "fellow Americans" in text, text

    with subtest("silence commits nothing"):
        clear_document()
        dictate(silence, 1500)
        wait_log("aux: 音声が聞き取れませんでした", 0, "no speech", 300)
        machine.sleep(1)
        save()
        assert saved_text() == "", saved_text()

    with subtest("Esc while recording"):
        clear_document()
        c = count("1 candidate(s)")
        t = count("文字起こし中")
        idle = count("-> Idle")
        machine.succeed(f"ln -sf {jfk} /tmp/sstt-input.wav")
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
        machine.succeed("pkill -STOP -f 'speech worker'")
        n = count("文字起こし中")
        c = count("1 candidate(s)")
        idle = count("-> Idle")
        ready = count("sstt-daemon: worker ready")
        dictate(jfk, 1000)
        wait_log("aux: 文字起こし中…", n, "transcribing")
        machine.send_key("esc")
        wait_log("-> Idle", idle, "daemon back to Idle", 300)
        wait_log("sstt-daemon: worker ready", ready, "worker killed and started again", 300)
        machine.sleep(5)
        assert count("1 candidate(s)") == c
        save()
        assert saved_text() == "", saved_text()

    with subtest("the next dictation works after the worker is killed"):
        machine.succeed("pkill -KILL -f 'speech worker'")
        c = count("1 candidate(s)")
        dictate(jfk, 1500)
        wait_log("1 candidate(s)", c, "candidate shown after the worker was killed", 900)
        machine.send_key("esc")
        machine.sleep(1)
        machine.send_key("1")
        machine.sleep(1)
        save()
        assert saved_text().strip() == "1", saved_text()
        clear_document()

    with subtest("Esc while the candidate list is shown"):
        c = count("1 candidate(s)")
        dictate(jfk, 1500)
        wait_log("1 candidate(s)", c, "candidate list shown", 900)
        machine.send_key("esc")
        machine.sleep(1)
        machine.send_key("1")
        machine.sleep(1)
        save()
        assert saved_text().strip() == "1", saved_text()

    with subtest("the inline candidate is not committed when focus leaves"):
        clear_document()
        c = count("1 candidate(s)")
        dictate(jfk, 1500)
        wait_log("1 candidate(s)", c, "candidate shown", 900)
        shell_eval("Main.overview.show()")
        machine.sleep(2)
        retry(focus_editor, 60)
        machine.sleep(2)
        screen = machine.get_screen_text()
        assert "fellow" not in screen, screen
        save()
        assert saved_text() == "", saved_text()

    with subtest("Esc on a candidate over a selection keeps the selection"):
        clear_document()
        machine.send_chars("keep")
        save()
        assert saved_text().strip() == "keep", saved_text()
        select_back(4)
        c = count("1 candidate(s)")
        dictate(jfk, 1500)
        wait_log("1 candidate(s)", c, "candidate shown", 900)
        machine.sleep(1)
        machine.screenshot("selection-window")
        screen = machine.get_screen_text()
        machine.log(f"screen text: {screen!r}")
        assert "fellow" in screen, screen
        machine.send_key("esc")
        machine.sleep(1)
        save()
        assert saved_text().strip() == "keep", saved_text()

    with subtest("confirming a candidate over a selection replaces the selection"):
        select_back(4)
        c = count("1 candidate(s)")
        dictate(jfk, 1500)
        wait_log("1 candidate(s)", c, "candidate shown", 900)
        machine.sleep(1)
        machine.send_key("1")
        machine.sleep(1)
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert "fellow Americans" in text, text
        assert "keep" not in text, text

    with subtest("the daemon stops a recording at its limit when no release arrives"):
        clear_document()
        machine.succeed(f"ln -sf {jfk} /tmp/sstt-input.wav")
        n = count("aux: 録音中…")
        t = count("aux: 文字起こし中…")
        c = count("1 candidate(s)")
        d = count("the daemon ended the recording")
        key_event("f8", True)
        wait_log("aux: 録音中…", n, "recording")
        wait_log("the daemon ended the recording", d, "daemon ended the recording", 60)
        wait_log("aux: 文字起こし中…", t, "transcribing")
        wait_log("1 candidate(s)", c, "candidate shown", 900)
        key_event("f8", False)
        machine.sleep(1)
        machine.screenshot("daemon-limit")
        screen = machine.get_screen_text()
        assert "fellow" in screen, screen
        machine.send_key("1")
        machine.sleep(1)
        save()
        assert "fellow Americans" in saved_text(), saved_text()

    with subtest("toggle: tap F8 to start, tap F8 again to stop, confirm the candidate"):
        clear_document()
        set_mode("Toggle")
        machine.succeed(f"ln -sf {jfk} /tmp/sstt-input.wav")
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
        machine.sleep(1)
        screen = machine.get_screen_text()
        assert "fellow" in screen, screen
        machine.send_key("1")
        machine.sleep(1)
        save()
        assert "fellow Americans" in saved_text(), saved_text()

    with subtest("toggle: holding F8 past the auto-repeat delay does not stop the recording"):
        clear_document()
        machine.succeed(f"ln -sf {jfk} /tmp/sstt-input.wav")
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
        machine.sleep(1)
        save()
        assert "fellow Americans" in saved_text(), saved_text()
        set_mode("PushToTalk")

    with subtest("the refined candidate arrives second; Space then Enter commits it"):
        clear_document()
        set_llm("ok")
        added = count("candidate added (total 2)")
        c = count("1 candidate(s)")
        dictate(jfk, 1500)
        wait_log("1 candidate(s)", c, "raw candidate shown", 900)
        wait_log("candidate added (total 2)", added, "refined candidate appended", 60)
        machine.sleep(1)
        machine.screenshot("refined-inline")
        screen = machine.get_screen_text()
        machine.log(f"screen text: {screen!r}")
        assert "fellow" in screen, screen
        assert "REFINED" not in screen, screen
        machine.send_key("spc")
        machine.sleep(1)
        machine.screenshot("refined-window")
        screen = machine.get_screen_text()
        machine.log(f"screen text: {screen!r}")
        assert "REFINED" in screen, screen
        machine.send_key("ret")
        machine.sleep(1)
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert text.strip() == "REFINED fellow Americans", text

    with subtest("Enter before the refinement arrives commits the raw transcript"):
        clear_document()
        set_llm("delay")
        added = count("candidate added")
        requests = len(mock_requests().splitlines())
        c = count("1 candidate(s)")
        dictate(jfk, 1500)
        wait_log("1 candidate(s)", c, "raw candidate shown", 900)
        machine.send_key("ret")
        machine.sleep(1)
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
        dictate(jfk, 1500)
        wait_log("1 candidate(s)", c, "raw candidate shown", 900)
        machine.wait_until_succeeds(
            f"test $(journalctl _UID={UID} --no-pager -o cat | grep -cE 'refinement failed: (timed out|no first token)') -gt {failed}",
            timeout=60,
        )
        machine.screenshot("stalled")
        machine.send_key("ret")
        machine.sleep(1)
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert "fellow Americans" in text and "REFINED" not in text, text

    with subtest("an error reply leaves the raw transcript confirmable"):
        clear_document()
        set_llm("error")
        failed = count("refinement failed: llm returned 500")
        c = count("1 candidate(s)")
        dictate(jfk, 1500)
        wait_log("1 candidate(s)", c, "raw candidate shown", 900)
        wait_log("refinement failed: llm returned 500", failed, "refinement failed", 60)
        machine.send_key("ret")
        machine.sleep(1)
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert "fellow Americans" in text and "REFINED" not in text, text

    with subtest("the mock receives the text before the cursor, and the logs do not"):
        clear_document()
        machine.send_chars("Before zzz.")
        machine.sleep(1)
        set_llm("ok")
        requests = len(mock_requests().splitlines())
        added = count("candidate added (total 2)")
        c = count("1 candidate(s)")
        dictate(jfk, 1500)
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
        machine.sleep(1)

    with subtest("a forged Candidates from another process is ignored"):
        clear_document()
        set_llm("error")
        forge = (
            "for id in $(seq 1 300); do"
            " dbus-send --session --type=signal /dev/sstt/Daemon1"
            " dev.sstt.Daemon1.Candidates uint64:$id array:string:FORGED; done"
        )
        machine.succeed("cat > /tmp/forge.sh <<'EOF'\n" + forge + "\nEOF")
        machine.succeed("pkill -STOP -f 'speech worker'")
        n = count("文字起こし中")
        c = count("1 candidate(s)")
        dictate(jfk, 1000)
        wait_log("aux: 文字起こし中…", n, "transcribing")
        machine.succeed(as_alice("sh /tmp/forge.sh"))
        machine.sleep(2)
        assert count("1 candidate(s)") == c, "a forged candidate was accepted"
        assert "FORGED" not in machine.get_screen_text()
        machine.succeed("pkill -CONT -f 'speech worker'")
        wait_log("1 candidate(s)", c, "genuine candidate shown", 900)
        added = count("candidate added")
        machine.succeed(as_alice("sh /tmp/forge.sh"))
        machine.sleep(2)
        assert count("candidate added") == added, "a forged candidate was appended"
        screen = machine.get_screen_text()
        assert "fellow" in screen and "FORGED" not in screen, screen
        machine.send_key("ret")
        machine.sleep(1)
        save()
        text = saved_text()
        machine.log(f"file content: {text!r}")
        assert "fellow Americans" in text and "FORGED" not in text, text

    machine.log("daemon and fcitx5 journal:\n" + journal())
except Exception:
    machine.screenshot("failure")
    machine.log("daemon and fcitx5 journal:\n" + machine.execute(f"journalctl _UID={UID} --no-pager -o cat")[1])
    raise
