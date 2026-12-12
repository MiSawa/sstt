import json
import os
import re
import struct
import subprocess
import time
from typing import Any

UID = machine.succeed("id -u alice").strip()
ENV = f"DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/{UID}/bus XDG_RUNTIME_DIR=/run/user/{UID} WAYLAND_DISPLAY=wayland-0"
TEXT = "alpha Quartz zebra beta"


def as_alice(cmd):
    return f"su - alice -c '{ENV} {cmd}'"


def journal():
    return machine.succeed(f"journalctl _UID={UID} --no-pager -o cat")


def count(pattern):
    return journal().count(pattern)


def mock_requests():
    return machine.succeed("cat /tmp/mock-requests.jsonl 2>/dev/null || true")


def set_rewrite_on_selection(on):
    value = "True" if on else "False"
    logged = f"rewrite_on_selection={'on' if on else 'off'}"
    n = count(logged)
    machine.succeed(
        "cat > /tmp/set-option.sh <<'EOF'\n"
        "gdbus call --session -d org.fcitx.Fcitx5 -o /controller"
        " -m org.fcitx.Fcitx.Controller1.SetConfig"
        ' "fcitx://config/addon/sstt" "<{\'$1\': <\'$2\'>}>"\n'
        "EOF"
    )
    machine.succeed(as_alice(f"sh /tmp/set-option.sh RewriteOnSelection {value}"))
    retry(lambda _: count(logged) > n, 30)


def transcriptions_asked():
    return len(machine.succeed("cat /tmp/mock-transcriptions.jsonl 2>/dev/null || true").splitlines())


def rewrites_sent(since):
    sent = [json.loads(line) for line in mock_requests().splitlines()][since:]
    return [b for b in sent if "<instruction>" in b["messages"][-1]["content"]]


def titles():
    return machine.succeed(as_alice("lswt"))


def open_app(launch, title):
    machine.succeed(as_alice(f"setsid {launch} >/dev/null 2>&1 &"))
    retry(lambda _: title in titles(), 120)
    machine.sleep(3)


def close_app(name, title):
    machine.succeed(as_alice(f"pkill -f {name}"))
    retry(lambda _: title not in titles(), 60)


def pointer_events(*events):
    qmp = machine.qmp_client
    assert qmp is not None
    args: Any = {"events": list(events)}
    qmp.send("input-send-event", args)


def screen_size():
    path = os.path.join(machine.out_dir, "size.png")
    machine.screenshot(path)
    with open(path, "rb") as f:
        return struct.unpack(">II", f.read(24)[16:24])


def mouse_to(x, y):
    width, height = screen_size()
    pointer_events(
        {"type": "abs", "data": {"axis": "x", "value": x * 32767 // width}},
        {"type": "abs", "data": {"axis": "y", "value": y * 32767 // height}},
    )


def button(down):
    pointer_events({"type": "btn", "data": {"down": down, "button": "left"}})


def click(x, y):
    mouse_to(x, y)
    time.sleep(0.2)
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
    for _ in range(5):
        time.sleep(0.5)
        machine.screenshot(path)
        tsv = subprocess.run(["tesseract", path, "-", "tsv"], capture_output=True, text=True, check=True).stdout
        for row in tsv.splitlines()[1:]:
            fields = row.split("\t")
            if len(fields) == 12 and fields[11].strip() == word:
                return tuple(map(int, fields[6:10]))
    raise Exception(f"{word!r} not found on the screen:\n{tsv}")


def drag_over(word):
    left, top, width, height = word_box(word)
    drag(left + 2, top + height // 2, left + width - 1, top + height // 2)


def select_back(n):
    machine.send_key("end")
    for _ in range(n):
        machine.send_key("shift-left")
    time.sleep(0.5)


def deselect():
    select_back(4)
    machine.send_key("right")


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
    refused = count("aux: 書き換えるには")
    machine.succeed("ln -sf " + jfk_head + " /tmp/sstt-input.wav")
    machine.send_monitor_command("sendkey f9 800")
    retry(lambda _: count("1 candidate(s), window") > shown or count("aux: 書き換えるには") > refused, 120)
    sent = rewrites_sent(requests)
    if not sent:
        return None
    return re.findall(r"<selection>(.*?)</selection>", sent[0]["messages"][-1]["content"], re.S)[0]


def confirm():
    changed = count("the selection changed; nothing committed")
    machine.send_key("ret")
    time.sleep(0.5)
    assert count("the selection changed; nothing committed") == changed, "the commit was refused"


try:
    machine.wait_for_unit("mock-llm.service")
    machine.wait_for_file(f"/run/user/{UID}/wayland-0")
    machine.wait_for_unit("default.target", "alice")
    machine.wait_until_succeeds(f"journalctl _UID={UID} --no-pager -o cat | grep -F 'sstt ready'", timeout=120)
    machine.wait_until_succeeds(
        f"journalctl _UID={UID} --no-pager -o cat | grep -F 'sstt-daemon: worker ready'", timeout=300
    )
    machine.succeed("echo ok > /tmp/mock-mode")

    machine.succeed(
        "cat > /tmp/t.html <<'EOF'\n<title>sstt page</title>"
        '<textarea autofocus style="width:90%;height:300px;font-size:36px;font-family:monospace"></textarea>\nEOF'
    )
    open_app("env MOZ_ENABLE_WAYLAND=1 firefox --new-window file:///tmp/t.html", "sstt page")
    click(400, 250)
    for how, select, chosen in [
        ("Shift+Left", lambda: select_back(4), "beta"),
        ("a drag", lambda: drag_over("Quartz"), "Quartz"),
        ("Ctrl+A", lambda: machine.send_key("ctrl-a"), TEXT),
    ]:
        with subtest(f"in Firefox a selection made by {how} is rewritten"):
            got = rewrite_over(select)
            assert got == chosen, got
            confirm()

    with subtest("in Firefox a selection removed with Right refuses the rewrite"):
        got = rewrite_over(deselect)
        if got is not None:
            machine.send_key("esc")
        assert got is None, f"{got!r} was taken as the selection after Right"
    with subtest("in Firefox Space asks for the other transcription and Enter commits it, and only its name is learned"):
        machine.send_key("ctrl-a")
        machine.send_key("delete")
        set_rewrite_on_selection(False)
        time.sleep(0.5)
        scores_file = "/home/alice/.local/state/sstt/scores.json"
        asked = transcriptions_asked()
        shown = count("1 candidate(s)")
        added = count("candidate added (total 2)")
        mock_added = count("candidate added (total 3)")
        machine.succeed("ln -sf " + jfk_head + " /tmp/sstt-input.wav")
        machine.send_monitor_command("sendkey f8 800")
        retry(lambda _: count("1 candidate(s)") > shown, 300)
        retry(lambda _: count("candidate added (total 2)") > added, 60)
        assert transcriptions_asked() == asked, "the other transcription ran before Space"
        from_mock = count("from mock")
        machine.send_key("spc")
        retry(lambda _: count("candidate added (total 3)") > mock_added, 60)
        retry(lambda _: count("from mock") > from_mock, 30)
        assert count("from qwen") > 0, "the candidate from qwen was not labelled"
        assert transcriptions_asked() == asked + 1, "Space did not ask for exactly one more transcription"
        machine.send_key("spc")
        time.sleep(0.5)
        machine.send_key("ret")
        machine.wait_until_succeeds(f"grep -q mock {scores_file}", timeout=30)
        raw = machine.succeed(f"cat {scores_file}")
        machine.log(f"scores.json: {raw}")
        scores = json.loads(raw)
        assert scores["mock"]["score"] >= 1, scores
        for name, entry in scores.items():
            assert name in ("qwen", "mock"), scores
            assert sorted(entry) == ["last_chosen", "score"], scores
        for secret in ["ZQMOCKSTT", "fellow", "REFINED", "Americans"]:
            assert secret not in raw, secret
        assert "ZQMOCKSTT" not in journal()
        set_rewrite_on_selection(True)

    close_app("firefox", "sstt page")

    with subtest("in gedit a selection made by Shift+Left is rewritten"):
        machine.succeed("su - alice -c 'touch /home/alice/gedit.txt'")
        open_app("gedit /home/alice/gedit.txt", "gedit.txt")
        got = rewrite_over(lambda: select_back(4))
        assert got == "beta", got
        confirm()
    close_app("gedit", "gedit.txt")

    machine.log("daemon and fcitx5 journal:\n" + journal())
except Exception:
    machine.screenshot("failure")
    machine.log("daemon and fcitx5 journal:\n" + machine.execute(f"journalctl _UID={UID} --no-pager -o cat")[1])
    raise
