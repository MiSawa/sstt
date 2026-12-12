#include <algorithm>
#include <cstdint>
#include <fcitx-config/configuration.h>
#include <fcitx-config/iniparser.h>
#include <fcitx-utils/capabilityflags.h>
#include <fcitx-utils/dbus/bus.h>
#include <fcitx-utils/dbus/message.h>
#include <fcitx-utils/dbus/servicewatcher.h>
#include <fcitx-utils/dbus/variant.h>
#include <fcitx-utils/eventloopinterface.h>
#include <fcitx-utils/i18n.h>
#include <fcitx-utils/key.h>
#include <fcitx-utils/keysymgen.h>
#include <fcitx-utils/log.h>
#include <fcitx-utils/rect.h>
#include <fcitx-utils/trackableobject.h>
#include <fcitx-utils/utf8.h>
#include <fcitx/addonfactory.h>
#include <fcitx/addoninstance.h>
#include <fcitx/addonmanager.h>
#include <fcitx/candidatelist.h>
#include <fcitx/event.h>
#include <fcitx/inputcontext.h>
#include <fcitx/inputpanel.h>
#include <fcitx/instance.h>
#include <fcitx/text.h>
#include <fcitx/userinterface.h>
#include <memory>
#include <optional>
#include <string>
#include <utility>
#include <variant>
#include <vector>

#include <dbus_public.h>
#include <xcb_public.h>

namespace fcitx {

FCITX_CONFIG_ENUM(HotkeyMode, PushToTalk, Toggle, TapOrHold);

FCITX_CONFIGURATION(
    SsttConfig,
    KeyListOption hotkey{
        this,
        "Hotkey",
        _("Hotkey"),
        {Key(FcitxKey_F8)},
        KeyListConstrain({KeyConstrainFlag::AllowModifierLess})};
    KeyListOption rewriteHotkey{
        this,
        "RewriteHotkey",
        _("Rewrite hotkey"),
        {Key(FcitxKey_F9)},
        KeyListConstrain({KeyConstrainFlag::AllowModifierLess})};
    Option<bool> rewriteOnSelection{
        this, "RewriteOnSelection",
        _("Rewrite when the hotkey is pressed over a selection"), true};
    Option<HotkeyMode> mode{this, "Mode", _("Mode"), HotkeyMode::PushToTalk};
    Option<int, IntConstrain> tapMilliseconds{
        this, "TapMilliseconds",
        _("Release within this time to keep recording (TapOrHold)"), 300,
        IntConstrain(50, 2000)};);

} // namespace fcitx

namespace {

using fcitx::HotkeyMode;

const fcitx::LogCategory &ssttLog() {
  static const fcitx::LogCategory category("sstt", fcitx::LogLevel::Info);
  return category;
}
#define SSTT_LOG() FCITX_LOGC(ssttLog, Info)
#define SSTT_DEBUG() FCITX_LOGC(ssttLog, Debug)

constexpr const char *kService = "dev.sstt.Daemon1";
constexpr const char *kPath = "/dev/sstt/Daemon1";
constexpr const char *kInterface = "dev.sstt.Daemon1";
constexpr const char *kConfigFile = "conf/sstt.conf";
constexpr uint64_t kCallTimeoutUsec = 5'000'000;
constexpr uint64_t kAuxLifetimeUsec = 3'000'000;
// How long before the last unreported caret move PRIMARY may have changed and
// still be this field's selection.
constexpr uint64_t kPrimaryLeadUsec = 300'000;
constexpr size_t kContextBeforeChars = 500;
constexpr size_t kContextAfterChars = 200;
constexpr size_t kCandidateHeadChars = 40;

struct Idle {};

struct Dictate {
  bool overSelection;
};
struct Rewrite {
  std::string selection;
  bool atEdge;
  std::string instruction;
};
using Kind = std::variant<Dictate, Rewrite>;

struct Session {
  fcitx::TrackableObjectReference<fcitx::InputContext> ic;
  uint64_t id;
  Kind kind;
};
struct Recording : Session {
  bool latched;
};
struct Transcribing : Session {};
struct Choosing : Session {
  std::vector<std::string> candidates;
  size_t index = 0;
  std::string notice;
};

struct Selection {
  std::string text;
  bool atEdge;
};

struct Reported {
  std::string text;
  unsigned int cursor;
  unsigned int anchor;
  bool operator==(const Reported &) const = default;
};

bool windowOnly(const Kind &kind) {
  if (const auto *dictate = std::get_if<Dictate>(&kind)) {
    return dictate->overSelection;
  }
  return true;
}

using State = std::variant<Idle, Recording, Transcribing, Choosing>;

const fcitx::KeyStates kModifierStates{
    fcitx::KeyState::Ctrl, fcitx::KeyState::Alt, fcitx::KeyState::Shift,
    fcitx::KeyState::Super};

struct Hold {
  int code;
  fcitx::KeySym sym;
  fcitx::KeyStates modifiers;
  uint64_t pressedAt;
};

Hold holdOf(const fcitx::Key &key) {
  return {key.code(), key.sym(), key.states() & kModifierStates,
          fcitx::now(CLOCK_MONOTONIC)};
}

bool sameKey(const Hold &hold, const fcitx::Key &key) {
  return hold.code == key.code() && (hold.code != 0 || hold.sym == key.sym());
}

bool releases(const Hold &hold, const fcitx::Key &key) {
  return sameKey(hold, key) ||
         (fcitx::Key::keySymToStates(key.sym()) & hold.modifiers);
}

bool latchedFromStart(HotkeyMode mode) { return mode == HotkeyMode::Toggle; }

bool latchesOnRelease(HotkeyMode mode, const Hold &hold, uint64_t tapUsec) {
  return mode == HotkeyMode::TapOrHold &&
         fcitx::now(CLOCK_MONOTONIC) - hold.pressedAt < tapUsec;
}

bool stopsRecording(bool latched, bool freshHotkeyPress, bool releasedHold) {
  return latched ? freshHotkeyPress : releasedHold;
}

std::string charSlice(const std::string &text, size_t from, size_t to) {
  const size_t length = fcitx::utf8::length(text);
  to = std::min(to, length);
  from = std::min(from, to);
  const auto offset = [&](size_t chars) {
    return chars == 0 ? 0
                      : static_cast<size_t>(
                            fcitx::utf8::ncharByteLength(text.begin(), chars));
  };
  return text.substr(offset(from), offset(to) - offset(from));
}

std::string displayOf(const std::string &text) {
  std::string head = charSlice(text, 0, kCandidateHeadChars);
  std::string shown;
  for (const char c : head) {
    if (c == '\n') {
      shown += " ⏎ ";
    } else {
      shown += c;
    }
  }
  const size_t length = fcitx::utf8::length(text);
  if (length > kCandidateHeadChars) {
    shown += "… (" + std::to_string(length) + " 字)";
  }
  return shown;
}

int digitOf(const fcitx::Key &key) {
  const auto sym = static_cast<uint32_t>(key.sym());
  if (sym >= FcitxKey_1 && sym <= FcitxKey_9) {
    return static_cast<int>(sym - FcitxKey_1);
  }
  if (sym >= FcitxKey_KP_1 && sym <= FcitxKey_KP_9) {
    return static_cast<int>(sym - FcitxKey_KP_1);
  }
  return -1;
}

bool isSym(const fcitx::Key &key, std::initializer_list<uint32_t> syms) {
  for (auto sym : syms) {
    if (static_cast<uint32_t>(key.sym()) == sym) {
      return true;
    }
  }
  return false;
}

} // namespace

class Sstt;

class Candidate : public fcitx::CandidateWord {
public:
  Candidate(Sstt *owner, size_t index, const std::string &label)
      : fcitx::CandidateWord(fcitx::Text(label)), owner_(owner), index_(index) {
  }
  void select(fcitx::InputContext *ic) const override;

private:
  Sstt *owner_;
  size_t index_;
};

class Sstt : public fcitx::AddonInstance {
public:
  explicit Sstt(fcitx::Instance *instance) : instance_(instance) {
    auto *dbus = instance_->addonManager().addon("dbus", true);
    bus_ = dbus ? dbus->call<fcitx::IDBusModule::bus>() : nullptr;
    if (!bus_) {
      SSTT_LOG() << "the dbus module has no bus; sstt stays inert";
      return;
    }

    reloadConfig();
    watchPrimary();

    using fcitx::EventType;
    handlers_.emplace_back(instance_->watchEvent(
        EventType::InputContextKeyEvent,
        fcitx::EventWatcherPhase::PreInputMethod, [this](fcitx::Event &event) {
          onKey(static_cast<fcitx::KeyEvent &>(event));
        }));
    for (auto type :
         {EventType::InputContextFocusOut, EventType::InputContextDestroyed}) {
      handlers_.emplace_back(instance_->watchEvent(
          type, fcitx::EventWatcherPhase::PreInputMethod,
          [this](fcitx::Event &event) {
            onLost(
                static_cast<fcitx::InputContextEvent &>(event).inputContext());
          }));
    }
    handlers_.emplace_back(instance_->watchEvent(
        EventType::InputContextFocusIn,
        fcitx::EventWatcherPhase::PreInputMethod, [this](fcitx::Event &event) {
          onFocusIn(
              static_cast<fcitx::InputContextEvent &>(event).inputContext());
        }));
    handlers_.emplace_back(instance_->watchEvent(
        EventType::InputContextCursorRectChanged,
        fcitx::EventWatcherPhase::PreInputMethod, [this](fcitx::Event &event) {
          onCaret(
              static_cast<fcitx::InputContextEvent &>(event).inputContext());
        }));
    handlers_.emplace_back(instance_->watchEvent(
        EventType::InputContextSurroundingTextUpdated,
        fcitx::EventWatcherPhase::PreInputMethod, [this](fcitx::Event &event) {
          onSurrounding(
              static_cast<fcitx::InputContextEvent &>(event).inputContext());
        }));
    handlers_.emplace_back(instance_->watchEvent(
        EventType::InputContextReset, fcitx::EventWatcherPhase::PreInputMethod,
        [this](fcitx::Event &event) {
          onReset(
              static_cast<fcitx::InputContextEvent &>(event).inputContext());
        }));

    watcher_ = std::make_unique<fcitx::dbus::ServiceWatcher>(*bus_);
    ownerWatch_ = watcher_->watchService(
        kService, [this](const std::string &, const std::string &,
                         const std::string &owner) { onOwner(owner); });

    candidatesMatch_ = bus_->addMatch(
        fcitx::dbus::MatchRule("", kPath, kInterface, "Candidates"),
        [this](fcitx::dbus::Message &msg) {
          if (!fromDaemon(msg)) {
            return true;
          }
          uint64_t session = 0;
          std::vector<std::string> candidates;
          msg >> session >> candidates;
          onCandidates(session, std::move(candidates));
          return true;
        });
    loadingMatch_ =
        bus_->addMatch(fcitx::dbus::MatchRule("", kPath, kInterface, "Loading"),
                       [this](fcitx::dbus::Message &msg) {
                         if (!fromDaemon(msg)) {
                           return true;
                         }
                         uint64_t session = 0;
                         bool loading = false;
                         msg >> session >> loading;
                         onLoading(session, loading);
                         return true;
                       });
    transcribingMatch_ = bus_->addMatch(
        fcitx::dbus::MatchRule("", kPath, kInterface, "Transcribing"),
        [this](fcitx::dbus::Message &msg) {
          if (!fromDaemon(msg)) {
            return true;
          }
          uint64_t session = 0;
          msg >> session;
          onTranscribing(session);
          return true;
        });
    instructionMatch_ = bus_->addMatch(
        fcitx::dbus::MatchRule("", kPath, kInterface, "Instruction"),
        [this](fcitx::dbus::Message &msg) {
          if (!fromDaemon(msg)) {
            return true;
          }
          uint64_t session = 0;
          std::string instruction;
          msg >> session >> instruction;
          onInstruction(session, std::move(instruction));
          return true;
        });
    failedMatch_ =
        bus_->addMatch(fcitx::dbus::MatchRule("", kPath, kInterface, "Failed"),
                       [this](fcitx::dbus::Message &msg) {
                         if (!fromDaemon(msg)) {
                           return true;
                         }
                         uint64_t session = 0;
                         std::string message;
                         msg >> session >> message;
                         onFailed(session, message);
                         return true;
                       });
    noticeMatch_ =
        bus_->addMatch(fcitx::dbus::MatchRule("", kPath, kInterface, "Notice"),
                       [this](fcitx::dbus::Message &msg) {
                         if (!fromDaemon(msg)) {
                           return true;
                         }
                         uint64_t session = 0;
                         std::string message;
                         msg >> session >> message;
                         onNotice(session, std::move(message));
                         return true;
                       });
    SSTT_LOG() << "sstt ready";
  }

  const fcitx::Configuration *getConfig() const override { return &config_; }

  void setConfig(const fcitx::RawConfig &raw) override {
    config_.load(raw, true);
    fcitx::safeSaveAsIni(config_, kConfigFile);
    logConfig();
  }

  void reloadConfig() override {
    fcitx::readAsIni(config_, kConfigFile);
    logConfig();
  }

  bool choose(size_t index) {
    auto *choosing = std::get_if<Choosing>(&state_);
    if (!choosing || index >= choosing->candidates.size()) {
      return false;
    }
    auto *ic = choosing->ic.get();
    const auto id = choosing->id;
    const auto text = choosing->candidates[index];
    const auto kind = choosing->kind;
    call("Cancel", id).send();
    finish(ic);
    if (!ic || !ic->hasFocus()) {
      return false;
    }
    if (const auto *rewrite = std::get_if<Rewrite>(&kind)) {
      const auto now = selectionOf(ic);
      if (!now || now->text != rewrite->selection) {
        SSTT_LOG() << "session " << id
                   << ": the selection changed; nothing committed";
        showAux(ic, "選択が変わったため、書き換えませんでした", true);
        return false;
      }
    }
    ic->commitString(text);
    distrust(ic, "the field has not reported its surrounding text since the "
                 "last commit");
    forgetPrimary("PRIMARY has not changed since the last commit");
    return true;
  }

private:
  bool fromDaemon(const fcitx::dbus::Message &msg) const {
    return !daemonOwner_.empty() && msg.sender() == daemonOwner_;
  }

  void onOwner(const std::string &owner) {
    daemonOwner_ = owner;
    if (owner.empty()) {
      if (auto *session = active()) {
        onFailed(session->id, "デーモンに接続できません");
      }
    }
  }

  void logConfig() const {
    SSTT_DEBUG() << "config: mode=" << fcitx::HotkeyModeToString(*config_.mode)
                 << " tap_ms=" << *config_.tapMilliseconds
                 << " hotkey=" << fcitx::Key::keyListToString(*config_.hotkey)
                 << " rewrite_hotkey="
                 << fcitx::Key::keyListToString(*config_.rewriteHotkey)
                 << " rewrite_on_selection="
                 << (*config_.rewriteOnSelection ? "on" : "off");
  }

  Session *active() {
    return std::visit(
        [](auto &s) -> Session * {
          if constexpr (std::is_base_of_v<Session, std::decay_t<decltype(s)>>) {
            return &s;
          } else {
            return nullptr;
          }
        },
        state_);
  }

  void onKey(fcitx::KeyEvent &event) {
    auto *ic = event.inputContext();
    const auto key = event.rawKey();
    const bool press = !event.isRelease();
    if (press) {
      resetByPointer_ = false;
    }

    const bool rewriteKey = press && key.checkKeyList(*config_.rewriteHotkey);
    const bool hotkey =
        rewriteKey || (press && key.checkKeyList(*config_.hotkey));
    const bool repeat = press && held_ && sameKey(*held_, key);
    const bool fresh = hotkey && !held_;
    const auto pressed = held_;
    const bool released = !press && pressed && releases(*pressed, key);
    if (released) {
      held_.reset();
    }

    auto *session = active();
    if (fresh && session && session->ic.get() == ic &&
        std::holds_alternative<Choosing>(state_)) {
      event.filterAndAccept();
      held_ = holdOf(key);
      if (!choose(std::get<Choosing>(state_).index)) {
        return;
      }
      session = nullptr;
    }
    if (!session) {
      if (repeat) {
        event.filterAndAccept();
        return;
      }
      if (!fresh || !eligible(ic)) {
        return;
      }
      event.filterAndAccept();
      held_ = holdOf(key);
      if (rewriteKey && !selectionOf(ic)) {
        showAux(ic, "書き換えるには、先に範囲を選んでください", true);
        return;
      }
      startRecording(ic, rewriteKey);
      return;
    }

    if (session->ic.get() != ic) {
      return;
    }
    event.filterAndAccept();
    if (fresh) {
      held_ = holdOf(key);
    }
    if (auto *recording = std::get_if<Recording>(&state_)) {
      if (released && !recording->latched &&
          latchesOnRelease(*config_.mode, *pressed, tapUsec())) {
        recording->latched = true;
      }
      if (stopsRecording(recording->latched, fresh, released)) {
        stopRecording();
        return;
      }
    }
    if (!press) {
      return;
    }
    if (isSym(key, {FcitxKey_Escape}) ||
        (std::holds_alternative<Choosing>(state_) &&
         isSym(key, {FcitxKey_BackSpace}))) {
      cancel();
    } else if (auto *choosing = std::get_if<Choosing>(&state_)) {
      onChoosingKey(*choosing, key);
    }
  }

  void onChoosingKey(Choosing &choosing, const fcitx::Key &key) {
    const bool shift = key.states().test(fcitx::KeyState::Shift);
    if (isSym(key, {FcitxKey_Return, FcitxKey_KP_Enter})) {
      choose(choosing.index);
    } else if (isSym(key, {FcitxKey_ISO_Left_Tab}) ||
               (shift && isSym(key, {FcitxKey_Tab}))) {
      move(choosing, -1);
    } else if (isSym(key, {FcitxKey_space, FcitxKey_Tab})) {
      move(choosing, 1);
    } else if (const int digit = digitOf(key); digit >= 0) {
      choose(static_cast<size_t>(digit));
    }
  }

  void move(Choosing &choosing, int step) {
    auto *ic = choosing.ic.get();
    if (!ic) {
      return;
    }
    const auto last = static_cast<int>(choosing.candidates.size()) - 1;
    const auto next =
        std::clamp(static_cast<int>(choosing.index) + step, 0, last);
    const bool window = ic->inputPanel().candidateList() != nullptr;
    if (static_cast<size_t>(next) == choosing.index && window) {
      return;
    }
    choosing.index = static_cast<size_t>(next);
    render(ic, choosing, true);
  }

  void onLost(fcitx::InputContext *ic) {
    held_.reset();
    auto *session = active();
    if (session && (session->ic.get() == ic || session->ic.get() == nullptr)) {
      cancel();
    }
  }

  void onReset(fcitx::InputContext *ic) {
    if (ic->hasFocus()) {
      resetByPointer_ = true;
    }
    auto *choosing = std::get_if<Choosing>(&state_);
    if (choosing && choosing->ic.get() == ic) {
      cancel();
    }
  }

  uint64_t tapUsec() const {
    return static_cast<uint64_t>(*config_.tapMilliseconds) * 1000;
  }

  void onSurrounding(fcitx::InputContext *ic) {
    const auto &surrounding = ic->surroundingText();
    if (!ic->hasFocus() || !surrounding.isValid()) {
      return;
    }
    Reported now{surrounding.text(), surrounding.cursor(),
                 surrounding.anchor()};
    const bool echo = reported_ == now;
    if (echo && (reportedBy_.get() != ic || reportedStale_)) {
      return;
    }
    reported_ = std::move(now);
    reportedBy_ = ic->watch();
    reportedStale_ = false;
    surroundingUpdated_ = ic->watch();
    reportedSinceFocus_ = ic->watch();
    caretReported_ = caretReported_ || !echo;
  }

  void onFocusIn(fcitx::InputContext *ic) {
    surroundingUpdated_ = {};
    reportedSinceFocus_ = {};
    distrusted_ = "the field has not reported its surrounding text since focus";
    forgetPrimary("PRIMARY has not changed since focus");
    caret_ = ic->cursorRect();
    caretReported_ = true;
    resetByPointer_ = false;
  }

  // GNOME Text Editor never reports a mouse or Ctrl+A selection as surrounding
  // text, but GNOME hands it to the XWayland PRIMARY, which fcitx5's xcb
  // module can read. Each change is read at once, so the hotkey need not wait.
  void watchPrimary() {
    xcb_ = instance_->addonManager().addon("xcb", true);
    if (!xcb_) {
      SSTT_LOG() << "no xcb module; mouse selections cannot be rewritten";
      return;
    }
    const auto main = xcb_->call<fcitx::IXCBModule::mainDisplay>();
    xcbCreated_ = xcb_->call<fcitx::IXCBModule::addConnectionCreatedCallback>(
        [this, main](const std::string &name, xcb_connection_t *, int,
                     fcitx::FocusGroup *) {
          if (primaryWatch_ || name != main) {
            return;
          }
          xcbDisplay_ = name;
          primaryWatch_ = xcb_->call<fcitx::IXCBModule::addSelection>(
              name, "PRIMARY", [this](xcb_atom_t) {
                primaryChangedAt_ = fcitx::now(CLOCK_MONOTONIC);
                readPrimary();
              });
          SSTT_DEBUG() << "watching PRIMARY on " << name;
        });
  }

  void readPrimary() {
    primary_.reset();
    primaryMissing_ = "PRIMARY is still being read";
    primaryRead_ = xcb_->call<fcitx::IXCBModule::convertSelection>(
        xcbDisplay_, "PRIMARY", "",
        [this](xcb_atom_t, const char *data, size_t length) {
          if (!data) {
            primaryMissing_ = "PRIMARY could not be read as text (fcitx5 reads "
                              "at most 1024 bytes of a selection)";
            return;
          }
          primary_ = std::string(data, length);
          primaryMissing_ = "PRIMARY is empty";
        });
  }

  // PRIMARY is one for the whole desktop and may still hold text that this
  // field no longer selects, so only a change after focus and after our own
  // commit counts.
  void forgetPrimary(const char *why) {
    primary_.reset();
    primaryRead_.reset();
    primaryMissing_ = why;
  }

  void onCaret(fcitx::InputContext *ic) {
    const auto &rect = ic->cursorRect();
    if (!ic->hasFocus() || rect == fcitx::Rect() || rect == caret_) {
      return;
    }
    caret_ = rect;
    if (std::exchange(caretReported_, false) && !resetByPointer_) {
      return;
    }
    caretMovedAt_ = fcitx::now(CLOCK_MONOTONIC);
    distrust(ic, "the caret moved without a surrounding text report (a mouse "
                 "selection, Ctrl+A, a click or a scroll)");
  }

  void distrust(fcitx::InputContext *ic, const char *why) {
    surroundingUpdated_ = {};
    reportedStale_ = reportedBy_.get() == ic;
    distrusted_ = why;
  }

  static bool eligible(fcitx::InputContext *ic) {
    const fcitx::CapabilityFlags blocked{fcitx::CapabilityFlag::Password,
                                         fcitx::CapabilityFlag::Sensitive};
    return ic->capabilityFlags().test(fcitx::CapabilityFlag::Preedit) &&
           !ic->capabilityFlags().testAny(blocked) &&
           ic->inputPanel().preedit().empty() &&
           ic->inputPanel().clientPreedit().empty();
  }

  fcitx::dbus::Message call(const char *member, uint64_t session) {
    auto msg = bus_->createMethodCall(kService, kPath, kInterface, member);
    msg << session;
    return msg;
  }

  std::optional<Selection> selectionOf(fcitx::InputContext *ic) const {
    const auto &surrounding = ic->surroundingText();
    const char *missing = nullptr;
    if (surroundingUpdated_.get() != ic) {
      // A drag changes PRIMARY just before its last caret move and a
      // double-click just after it. Qt and Chromium keep PRIMARY when a click
      // removes the selection, so a PRIMARY older than the last move is stale.
      const bool fresh = primaryChangedAt_ + kPrimaryLeadUsec >= caretMovedAt_;
      if (reportedSinceFocus_.get() == ic && primary_ && !primary_->empty() &&
          fresh) {
        SSTT_DEBUG() << "selection taken from PRIMARY (" << distrusted_ << ")";
        return Selection{*primary_, false};
      }
      SSTT_DEBUG() << "no selection: " << distrusted_ << "; "
                   << (reportedSinceFocus_.get() != ic
                           ? "the field has never reported itself, so PRIMARY "
                             "is not used"
                       : !primary_ || primary_->empty()
                           ? primaryMissing_
                           : "PRIMARY changed over 300 ms before the last "
                             "unreported caret move, so it is an old "
                             "selection");
      return std::nullopt;
    }
    if (!surrounding.isValid()) {
      missing = "the surrounding text is not valid";
    } else if (surrounding.cursor() == surrounding.anchor()) {
      missing = "the cursor equals the anchor";
    } else if (surrounding.selectedText().empty()) {
      missing = "the selected text is empty";
    }
    if (missing) {
      SSTT_DEBUG() << "no selection: " << missing;
      return std::nullopt;
    }
    auto text = surrounding.selectedText();
    const auto low = std::min(surrounding.cursor(), surrounding.anchor());
    const auto high = std::max(surrounding.cursor(), surrounding.anchor());
    return Selection{std::move(text),
                     low == 0 ||
                         high >= fcitx::utf8::length(surrounding.text())};
  }

  void startRecording(fcitx::InputContext *ic, bool rewriteKey) {
    const auto id = nextSession_++;
    const auto selection = selectionOf(ic);
    Kind kind = Dictate{selection.has_value()};
    if (selection && (rewriteKey || *config_.rewriteOnSelection)) {
      kind = Rewrite{selection->text, selection->atEdge, ""};
      if (selection->atEdge) {
        SSTT_DEBUG()
            << "session " << id
            << ": the selection touches an end of the surrounding text";
      }
    }
    state_ =
        Recording{{ic->watch(), id, kind}, latchedFromStart(*config_.mode)};
    showAux(ic, "録音中…");
    auto start = call("Start", id);
    auto context = contextOf(ic);
    if (const auto *rewrite = std::get_if<Rewrite>(&kind)) {
      context.emplace_back("mode",
                           fcitx::dbus::Variant(std::string("rewrite")));
      context.emplace_back("selection",
                           fcitx::dbus::Variant(rewrite->selection));
    }
    start << context;
    startSlot_ = start.callAsync(
        kCallTimeoutUsec, [this, id](fcitx::dbus::Message &reply) {
          if (reply.isError()) {
            onFailed(id, "デーモンに接続できません: " + reply.errorMessage());
          }
          return true;
        });
  }

  uint64_t beginTranscribing() {
    auto *recording = std::get_if<Recording>(&state_);
    const auto id = recording->id;
    auto *ic = recording->ic.get();
    state_ = Transcribing{{recording->ic, id, recording->kind}};
    if (ic) {
      showAux(ic, "文字起こし中…");
    }
    return id;
  }

  void onTranscribing(uint64_t session) {
    auto *recording = std::get_if<Recording>(&state_);
    if (!recording || recording->id != session) {
      return;
    }
    SSTT_LOG() << "session " << session << ": the daemon ended the recording";
    beginTranscribing();
  }

  void stopRecording() {
    const auto id = beginTranscribing();
    stopSlot_ = call("Stop", id)
                    .callAsync(kCallTimeoutUsec,
                               [this, id](fcitx::dbus::Message &reply) {
                                 if (reply.isError()) {
                                   onFailed(id, "デーモンに接続できません: " +
                                                    reply.errorMessage());
                                 }
                                 return true;
                               });
  }

  void cancel() {
    auto *session = active();
    const auto id = session->id;
    auto *ic = session->ic.get();
    call("Cancel", id).send();
    finish(ic);
  }

  using Context =
      std::vector<fcitx::dbus::DictEntry<std::string, fcitx::dbus::Variant>>;

  Context contextOf(fcitx::InputContext *ic) const {
    std::string before, after;
    const auto &surrounding = ic->surroundingText();
    if (surroundingUpdated_.get() == ic && surrounding.isValid()) {
      const auto low = std::min(surrounding.cursor(), surrounding.anchor());
      const auto high = std::max(surrounding.cursor(), surrounding.anchor());
      before = charSlice(
          surrounding.text(),
          low > kContextBeforeChars ? low - kContextBeforeChars : 0, low);
      after = charSlice(surrounding.text(), high, high + kContextAfterChars);
    }
    Context context;
    context.emplace_back("before", fcitx::dbus::Variant(std::move(before)));
    context.emplace_back("after", fcitx::dbus::Variant(std::move(after)));
    return context;
  }

  void onInstruction(uint64_t session, const std::string &instruction) {
    auto *transcribing = std::get_if<Transcribing>(&state_);
    auto *rewrite =
        transcribing ? std::get_if<Rewrite>(&transcribing->kind) : nullptr;
    if (!rewrite || transcribing->id != session || !transcribing->ic.get()) {
      return;
    }
    rewrite->instruction = instruction;
    SSTT_DEBUG() << "session " << session << ": instruction heard";
    showAux(transcribing->ic.get(), instructionAux(instruction), false, true);
  }

  static std::string instructionAux(const std::string &instruction) {
    return "書き換え：«" + instruction + "»";
  }

  void onCandidates(uint64_t session, std::vector<std::string> candidates) {
    if (auto *choosing = std::get_if<Choosing>(&state_);
        choosing && choosing->id == session) {
      append(*choosing, std::move(candidates));
      return;
    }
    auto *transcribing = std::get_if<Transcribing>(&state_);
    if (!transcribing || transcribing->id != session) {
      return;
    }
    auto *ic = transcribing->ic.get();
    if (!ic) {
      finish(nullptr);
      return;
    }
    if (candidates.empty()) {
      finish(ic);
      showAux(ic, "音声が聞き取れませんでした", true);
      return;
    }
    const bool window = windowOnly(transcribing->kind);
    SSTT_DEBUG() << "session " << session << ": " << candidates.size()
                 << " candidate(s), " << (window ? "window" : "inline");
    state_ = Choosing{{transcribing->ic, session, transcribing->kind},
                      std::move(candidates)};
    auto &choosing = std::get<Choosing>(state_);
    render(ic, choosing, window);
  }

  void onNotice(uint64_t session, std::string message) {
    auto *choosing = std::get_if<Choosing>(&state_);
    if (!choosing || choosing->id != session || !choosing->ic.get()) {
      return;
    }
    SSTT_DEBUG() << "session " << session << ": notice shown";
    choosing->notice = std::move(message);
    render(choosing->ic.get(), *choosing,
           choosing->ic.get()->inputPanel().candidateList() != nullptr);
  }

  void append(Choosing &choosing, std::vector<std::string> candidates) {
    auto *ic = choosing.ic.get();
    if (!ic || candidates.empty()) {
      return;
    }
    for (auto &candidate : candidates) {
      choosing.candidates.push_back(std::move(candidate));
    }
    SSTT_DEBUG() << "session " << choosing.id << ": candidate added (total "
                 << choosing.candidates.size() << ")";
    render(ic, choosing, ic->inputPanel().candidateList() != nullptr);
  }

  void render(fcitx::InputContext *ic, const Choosing &choosing, bool window) {
    auto &panel = ic->inputPanel();
    panel.reset();
    const auto count = choosing.candidates.size();
    const auto *rewrite = std::get_if<Rewrite>(&choosing.kind);
    std::string aux =
        rewrite ? instructionAux(rewrite->instruction) : std::string();
    if (count > 1) {
      aux += std::string(aux.empty() ? "" : " ") +
             std::to_string(choosing.index + 1) + "/" + std::to_string(count);
    }
    if (!choosing.notice.empty()) {
      aux += std::string(aux.empty() ? "" : " ") + choosing.notice;
    }
    if (!aux.empty()) {
      panel.setAuxUp(fcitx::Text(aux));
    }
    if (rewrite && rewrite->atEdge) {
      panel.setAuxDown(fcitx::Text(
          "選択が前後の文の端に接しています。切れている恐れがあります"));
    }
    if (window) {
      auto list = std::make_unique<fcitx::CommonCandidateList>();
      list->setPageSize(static_cast<int>(std::max<size_t>(count, 5)));
      list->setLayoutHint(fcitx::CandidateLayoutHint::Vertical);
      for (size_t i = 0; i < count; ++i) {
        list->append<Candidate>(this, i,
                                rewrite ? displayOf(choosing.candidates[i])
                                        : choosing.candidates[i]);
      }
      list->setGlobalCursorIndex(static_cast<int>(choosing.index));
      panel.setCandidateList(std::move(list));
    }
    if (!windowOnly(choosing.kind)) {
      const auto &current = choosing.candidates[choosing.index];
      fcitx::Text preedit;
      preedit.append(current, {fcitx::TextFormatFlag::Underline,
                               fcitx::TextFormatFlag::DontCommit});
      preedit.setCursor(static_cast<int>(current.size()));
      panel.setClientPreedit(preedit);
      ic->updatePreedit();
    }
    ic->updateUserInterface(fcitx::UserInterfaceComponent::InputPanel);
  }

  void onLoading(uint64_t session, bool loading) {
    auto *current = active();
    if (!current || current->id != session || !current->ic.get()) {
      return;
    }
    auto *ic = current->ic.get();
    if (std::holds_alternative<Recording>(state_)) {
      showAux(ic, loading ? "録音中…（モデルを読み込み中）" : "録音中…");
    } else if (std::holds_alternative<Transcribing>(state_)) {
      showAux(ic, loading ? "モデルを読み込み中…" : "文字起こし中…");
    }
  }

  void onFailed(uint64_t session, const std::string &message) {
    auto *current = active();
    if (!current || current->id != session ||
        std::holds_alternative<Choosing>(state_)) {
      return;
    }
    auto *ic = current->ic.get();
    SSTT_LOG() << "session " << session << " failed: " << message;
    finish(ic);
    if (ic) {
      showAux(ic, message, true);
    }
  }

  void finish(fcitx::InputContext *ic) {
    state_ = Idle{};
    if (ic) {
      ic->inputPanel().reset();
      ic->updatePreedit();
      ic->updateUserInterface(fcitx::UserInterfaceComponent::InputPanel);
    }
  }

  void showAux(fcitx::InputContext *ic, const std::string &text,
               bool transient = false, bool sensitive = false) {
    if (!sensitive) {
      SSTT_DEBUG() << "aux: " << text;
    }
    ic->inputPanel().reset();
    ic->inputPanel().setAuxUp(fcitx::Text(text));
    ic->updateUserInterface(fcitx::UserInterfaceComponent::InputPanel);
    auxTimer_.reset();
    if (transient) {
      auxTimer_ = instance_->eventLoop().addTimeEvent(
          CLOCK_MONOTONIC, fcitx::now(CLOCK_MONOTONIC) + kAuxLifetimeUsec, 0,
          [this, ref = ic->watch()](fcitx::EventSourceTime *, uint64_t) {
            if (auto *ic = ref.get(); ic && !active()) {
              ic->inputPanel().reset();
              ic->updateUserInterface(
                  fcitx::UserInterfaceComponent::InputPanel);
            }
            return true;
          });
    }
  }

  fcitx::Instance *instance_;
  fcitx::dbus::Bus *bus_ = nullptr;
  State state_ = Idle{};
  uint64_t nextSession_ = 1;
  std::optional<Hold> held_;
  fcitx::SsttConfig config_;
  std::string daemonOwner_;
  std::unique_ptr<fcitx::dbus::ServiceWatcher> watcher_;
  std::unique_ptr<fcitx::dbus::ServiceWatcherEntry> ownerWatch_;
  fcitx::TrackableObjectReference<fcitx::InputContext> surroundingUpdated_;
  std::optional<Reported> reported_;
  fcitx::TrackableObjectReference<fcitx::InputContext> reportedBy_;
  bool reportedStale_ = false;
  const char *distrusted_ =
      "the field has not reported its surrounding text since focus";
  fcitx::Rect caret_;
  bool caretReported_ = false;
  bool resetByPointer_ = false;
  fcitx::TrackableObjectReference<fcitx::InputContext> reportedSinceFocus_;
  fcitx::AddonInstance *xcb_ = nullptr;
  std::string xcbDisplay_;
  std::unique_ptr<fcitx::HandlerTableEntry<fcitx::XCBConnectionCreated>>
      xcbCreated_;
  std::unique_ptr<fcitx::HandlerTableEntry<fcitx::XCBSelectionNotifyCallback>>
      primaryWatch_;
  std::unique_ptr<fcitx::HandlerTableEntryBase> primaryRead_;
  std::optional<std::string> primary_;
  const char *primaryMissing_ = "PRIMARY has not changed since focus";
  uint64_t primaryChangedAt_ = 0;
  uint64_t caretMovedAt_ = 0;
  std::unique_ptr<fcitx::dbus::Slot> candidatesMatch_, loadingMatch_,
      failedMatch_, noticeMatch_, transcribingMatch_, instructionMatch_,
      startSlot_, stopSlot_;
  std::unique_ptr<fcitx::EventSourceTime> auxTimer_;
  std::vector<std::unique_ptr<fcitx::HandlerTableEntry<fcitx::EventHandler>>>
      handlers_;
};

void Candidate::select(fcitx::InputContext *) const { owner_->choose(index_); }

class SsttFactory : public fcitx::AddonFactory {
public:
  fcitx::AddonInstance *create(fcitx::AddonManager *manager) override {
    return new Sstt(manager->instance());
  }
};

FCITX_ADDON_FACTORY(SsttFactory)
