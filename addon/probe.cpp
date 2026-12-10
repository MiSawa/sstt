#include <cstdio>
#include <cstdlib>
#include <fcitx-utils/capabilityflags.h>
#include <fcitx-utils/key.h>
#include <fcitx-utils/log.h>
#include <fcitx/addonfactory.h>
#include <fcitx/addoninstance.h>
#include <fcitx/addonmanager.h>
#include <fcitx/event.h>
#include <fcitx/inputcontext.h>
#include <fcitx/instance.h>
#include <memory>
#include <string>
#include <utility>
#include <vector>

namespace {

const fcitx::LogCategory &probeLog() {
  static const fcitx::LogCategory category("sstt-probe", fcitx::LogLevel::Info);
  return category;
}
#define PROBE_LOG() FCITX_LOGC(probeLog, Info)

std::string states(fcitx::KeyStates s) {
  std::string out;
  auto add = [&](fcitx::KeyState bit, const char *name) {
    if (s.test(bit)) {
      out += out.empty() ? name : std::string("|") + name;
    }
  };
  add(fcitx::KeyState::Shift, "Shift");
  add(fcitx::KeyState::CapsLock, "CapsLock");
  add(fcitx::KeyState::Ctrl, "Ctrl");
  add(fcitx::KeyState::Alt, "Alt");
  add(fcitx::KeyState::NumLock, "NumLock");
  add(fcitx::KeyState::Hyper, "Hyper");
  add(fcitx::KeyState::Super, "Super");
  add(fcitx::KeyState::Super2, "Super2");
  add(fcitx::KeyState::Meta, "Meta");
  add(fcitx::KeyState::Virtual, "Virtual");
  add(fcitx::KeyState::Repeat, "Repeat");
  return out.empty() ? "none" : out;
}

std::string capabilities(fcitx::CapabilityFlags f) {
  using fcitx::CapabilityFlag;
  static constexpr std::pair<CapabilityFlag, const char *> names[] = {
      {CapabilityFlag::ClientSideUI, "ClientSideUI"},
      {CapabilityFlag::Preedit, "Preedit"},
      {CapabilityFlag::ClientSideControlState, "ClientSideControlState"},
      {CapabilityFlag::Password, "Password"},
      {CapabilityFlag::FormattedPreedit, "FormattedPreedit"},
      {CapabilityFlag::ClientUnfocusCommit, "ClientUnfocusCommit"},
      {CapabilityFlag::SurroundingText, "SurroundingText"},
      {CapabilityFlag::Email, "Email"},
      {CapabilityFlag::Digit, "Digit"},
      {CapabilityFlag::Url, "Url"},
      {CapabilityFlag::Number, "Number"},
      {CapabilityFlag::Terminal, "Terminal"},
      {CapabilityFlag::Multiline, "Multiline"},
      {CapabilityFlag::Sensitive, "Sensitive"},
      {CapabilityFlag::KeyEventOrderFix, "KeyEventOrderFix"},
      {CapabilityFlag::ReportKeyRepeat, "ReportKeyRepeat"},
  };
  std::string out;
  for (const auto &[flag, name] : names) {
    if (f.test(flag)) {
      out += out.empty() ? name : std::string("|") + name;
    }
  }
  return out.empty() ? "none" : out;
}

std::string icId(fcitx::InputContext *ic) {
  char buf[9];
  const auto &u = ic->uuid();
  std::snprintf(buf, sizeof(buf), "%02x%02x%02x%02x", u[0], u[1], u[2], u[3]);
  return buf;
}

std::string quoted(const std::string &text) {
  std::string out = "\"";
  for (char c : text) {
    if (c == '\n') {
      out += "\\n";
    } else if (c == '"' || c == '\\') {
      out += '\\';
      out += c;
    } else {
      out += c;
    }
  }
  return out + "\"";
}

std::string context(fcitx::InputContext *ic, const char *kind) {
  const auto &st = ic->surroundingText();
  return "ic=" + icId(ic) + " program=" + ic->program() +
         " frontend=" + std::string(ic->frontendName()) + " kind=" + kind +
         " valid=" + (st.isValid() ? "1" : "0") +
         " textBytes=" + std::to_string(st.text().size()) +
         " cursor=" + std::to_string(st.cursor()) +
         " anchor=" + std::to_string(st.anchor()) +
         " selectedBytes=" + std::to_string(st.selectedText().size()) +
         " text=" + quoted(st.text()) +
         " caps=" + capabilities(ic->capabilityFlags());
}

} // namespace

class SsttProbe : public fcitx::AddonInstance {
public:
  explicit SsttProbe(fcitx::Instance *instance) : instance_(instance) {
    using fcitx::EventType;
    handlers_.emplace_back(instance_->watchEvent(
        EventType::InputContextKeyEvent,
        fcitx::EventWatcherPhase::PreInputMethod, [this](fcitx::Event &event) {
          onKey(static_cast<fcitx::KeyEvent &>(event));
        }));
    auto simple = [this](EventType type, const char *kind) {
      handlers_.emplace_back(instance_->watchEvent(
          type, fcitx::EventWatcherPhase::PreInputMethod,
          [kind](fcitx::Event &event) {
            auto *ic =
                static_cast<fcitx::InputContextEvent &>(event).inputContext();
            PROBE_LOG() << "ProbeEvent " << context(ic, kind);
          }));
    };
    simple(EventType::InputContextReset, "reset");
    simple(EventType::InputContextFocusIn, "focusin");
    simple(EventType::InputContextFocusOut, "focusout");
    PROBE_LOG() << "sstt-probe ready: F7 commit, F8 replace selection, F9 "
                   "commit newline";
  }

private:
  void onKey(fcitx::KeyEvent &event) {
    auto *ic = event.inputContext();
    const auto key = event.rawKey();
    PROBE_LOG() << "ProbeEvent "
                << context(ic, event.isRelease() ? "release" : "press")
                << " keycode=" << event.origKey().code()
                << " sym=" << fcitx::Key(key.sym()).toString()
                << " states=" << states(key.states())
                << " isRelease=" << (event.isRelease() ? 1 : 0);

    const auto sym = key.sym();
    if (sym != FcitxKey_F7 && sym != FcitxKey_F8 && sym != FcitxKey_F9) {
      return;
    }
    event.filterAndAccept();
    if (event.isRelease()) {
      return;
    }
    if (sym == FcitxKey_F7) {
      ic->commitString("[sstt]");
    } else if (sym == FcitxKey_F8) {
      const auto &st = ic->surroundingText();
      if (st.isValid() && st.cursor() != st.anchor()) {
        const int cursor = st.cursor();
        const int anchor = st.anchor();
        ic->deleteSurroundingText(anchor < cursor ? anchor - cursor : 0,
                                  std::abs(cursor - anchor));
      }
      ic->commitString("[sstt]");
    } else {
      ic->commitString("[sstt-1]\n[sstt-2]");
    }
  }

  fcitx::Instance *instance_;
  std::vector<std::unique_ptr<fcitx::HandlerTableEntry<fcitx::EventHandler>>>
      handlers_;
};

class SsttProbeFactory : public fcitx::AddonFactory {
public:
  fcitx::AddonInstance *create(fcitx::AddonManager *manager) override {
    return new SsttProbe(manager->instance());
  }
};

FCITX_ADDON_FACTORY(SsttProbeFactory)
