#include <cstdint>
#include <fcitx-utils/capabilityflags.h>
#include <fcitx-utils/dbus/bus.h>
#include <fcitx-utils/eventloopinterface.h>
#include <fcitx-utils/key.h>
#include <fcitx-utils/keysymgen.h>
#include <fcitx-utils/log.h>
#include <fcitx-utils/trackableobject.h>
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
#include <string>
#include <utility>
#include <variant>
#include <vector>

#include <dbus_public.h>

namespace {

const fcitx::LogCategory &ssttLog() {
  static const fcitx::LogCategory category("sstt", fcitx::LogLevel::Info);
  return category;
}
#define SSTT_LOG() FCITX_LOGC(ssttLog, Info)

constexpr const char *kService = "dev.sstt.Daemon1";
constexpr const char *kPath = "/dev/sstt/Daemon1";
constexpr const char *kInterface = "dev.sstt.Daemon1";
constexpr uint64_t kCallTimeoutUsec = 5'000'000;
constexpr uint64_t kAuxLifetimeUsec = 3'000'000;

struct Idle {};

struct Session {
  fcitx::TrackableObjectReference<fcitx::InputContext> ic;
  uint64_t id;
  bool overSelection;
};
struct Recording : Session {};
struct Transcribing : Session {};
struct Choosing : Session {
  std::vector<std::string> candidates;
};

using State = std::variant<Idle, Recording, Transcribing, Choosing>;

bool isHotkey(const fcitx::Key &key) {
  const fcitx::KeyStates modifiers{fcitx::KeyState::Ctrl, fcitx::KeyState::Alt,
                                   fcitx::KeyState::Shift,
                                   fcitx::KeyState::Super};
  return key.sym() == FcitxKey_F8 && !(key.states() & modifiers);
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
  Candidate(Sstt *owner, size_t index, const std::string &text)
      : fcitx::CandidateWord(fcitx::Text(text)), owner_(owner), index_(index) {}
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
        fcitx::EventWatcherPhase::PreInputMethod,
        [this](fcitx::Event &) { surroundingUpdated_ = {}; }));
    handlers_.emplace_back(instance_->watchEvent(
        EventType::InputContextSurroundingTextUpdated,
        fcitx::EventWatcherPhase::PreInputMethod, [this](fcitx::Event &event) {
          surroundingUpdated_ = static_cast<fcitx::InputContextEvent &>(event)
                                    .inputContext()
                                    ->watch();
        }));
    handlers_.emplace_back(instance_->watchEvent(
        EventType::InputContextReset, fcitx::EventWatcherPhase::PreInputMethod,
        [this](fcitx::Event &event) {
          onReset(
              static_cast<fcitx::InputContextEvent &>(event).inputContext());
        }));

    candidatesMatch_ = bus_->addMatch(
        fcitx::dbus::MatchRule("", kPath, kInterface, "Candidates"),
        [this](fcitx::dbus::Message &msg) {
          uint64_t session = 0;
          std::vector<std::string> candidates;
          msg >> session >> candidates;
          onCandidates(session, std::move(candidates));
          return true;
        });
    loadingMatch_ =
        bus_->addMatch(fcitx::dbus::MatchRule("", kPath, kInterface, "Loading"),
                       [this](fcitx::dbus::Message &msg) {
                         uint64_t session = 0;
                         bool loading = false;
                         msg >> session >> loading;
                         onLoading(session, loading);
                         return true;
                       });
    failedMatch_ =
        bus_->addMatch(fcitx::dbus::MatchRule("", kPath, kInterface, "Failed"),
                       [this](fcitx::dbus::Message &msg) {
                         uint64_t session = 0;
                         std::string message;
                         msg >> session >> message;
                         onFailed(session, message);
                         return true;
                       });
    SSTT_LOG() << "sstt ready: hold F8 to dictate";
  }

  void choose(size_t index) {
    auto *choosing = std::get_if<Choosing>(&state_);
    if (!choosing || index >= choosing->candidates.size()) {
      return;
    }
    auto *ic = choosing->ic.get();
    const auto text = choosing->candidates[index];
    finish(ic);
    if (ic && ic->hasFocus()) {
      ic->commitString(text);
    }
  }

private:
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
    const bool hotkey = isHotkey(key);
    const bool press = !event.isRelease();

    auto *session = active();
    if (!session) {
      if (!hotkey) {
        return;
      }
      if (!press) {
        hotkeyDown_ = false;
        return;
      }
      if (hotkeyDown_) {
        event.filterAndAccept();
        return;
      }
      if (!eligible(ic)) {
        return;
      }
      event.filterAndAccept();
      hotkeyDown_ = true;
      startRecording(ic);
      return;
    }

    if (session->ic.get() != ic) {
      return;
    }
    event.filterAndAccept();
    if (hotkey && !press) {
      hotkeyDown_ = false;
    }
    if (!press) {
      if (hotkey && std::holds_alternative<Recording>(state_)) {
        stopRecording();
      }
      return;
    }
    if (isSym(key, {FcitxKey_Escape})) {
      cancel();
    } else if (std::holds_alternative<Choosing>(state_) &&
               isSym(key, {FcitxKey_1, FcitxKey_KP_1, FcitxKey_Return,
                           FcitxKey_KP_Enter, FcitxKey_space})) {
      choose(0);
    }
  }

  void onLost(fcitx::InputContext *ic) {
    hotkeyDown_ = false;
    auto *session = active();
    if (session && (session->ic.get() == ic || session->ic.get() == nullptr)) {
      cancel();
    }
  }

  void onReset(fcitx::InputContext *ic) {
    auto *choosing = std::get_if<Choosing>(&state_);
    if (choosing && choosing->ic.get() == ic) {
      cancel();
    }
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

  void startRecording(fcitx::InputContext *ic) {
    const auto id = nextSession_++;
    const auto &surrounding = ic->surroundingText();
    const bool overSelection = surroundingUpdated_.get() == ic &&
                               surrounding.isValid() &&
                               surrounding.cursor() != surrounding.anchor();
    state_ = Recording{{ic->watch(), id, overSelection}};
    showAux(ic, "録音中…");
    startSlot_ = call("Start", id)
                     .callAsync(kCallTimeoutUsec,
                                [this, id](fcitx::dbus::Message &reply) {
                                  if (reply.isError()) {
                                    onFailed(id, "デーモンに接続できません: " +
                                                     reply.errorMessage());
                                  }
                                  return true;
                                });
  }

  void stopRecording() {
    auto *recording = std::get_if<Recording>(&state_);
    const auto id = recording->id;
    auto *ic = recording->ic.get();
    state_ = Transcribing{{recording->ic, id, recording->overSelection}};
    if (ic) {
      showAux(ic, "文字起こし中…");
    }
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

  void onCandidates(uint64_t session, std::vector<std::string> candidates) {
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
    SSTT_LOG() << "session " << session << ": " << candidates.size()
               << " candidate(s)";
    ic->inputPanel().reset();
    if (transcribing->overSelection) {
      auto list = std::make_unique<fcitx::CommonCandidateList>();
      for (size_t i = 0; i < candidates.size(); ++i) {
        list->append<Candidate>(this, i, candidates[i]);
      }
      ic->inputPanel().setCandidateList(std::move(list));
    } else {
      fcitx::Text preedit;
      preedit.append(candidates.front(), {fcitx::TextFormatFlag::Underline,
                                          fcitx::TextFormatFlag::DontCommit});
      preedit.setCursor(static_cast<int>(candidates.front().size()));
      ic->inputPanel().setClientPreedit(preedit);
      ic->updatePreedit();
    }
    ic->updateUserInterface(fcitx::UserInterfaceComponent::InputPanel);
    state_ = Choosing{{transcribing->ic, session, transcribing->overSelection},
                      std::move(candidates)};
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
               bool transient = false) {
    SSTT_LOG() << "aux: " << text;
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
  bool hotkeyDown_ = false;
  fcitx::TrackableObjectReference<fcitx::InputContext> surroundingUpdated_;
  std::unique_ptr<fcitx::dbus::Slot> candidatesMatch_, loadingMatch_,
      failedMatch_, startSlot_, stopSlot_;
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
