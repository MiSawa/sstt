#include <algorithm>
#include <cerrno>
#include <cstdint>
#include <cstdlib>
#include <cstring>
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
#include <fcitx-utils/unixfd.h>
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
#include <fcntl.h>
#include <functional>
#include <iterator>
#include <memory>
#include <optional>
#include <poll.h>
#include <string>
#include <string_view>
#include <unistd.h>
#include <utility>
#include <variant>
#include <vector>

#include <dbus_public.h>
#include <wayland-client.h>
#include <wayland-ext-data-control-v1-client-protocol.h>
#include <xcb/xcb.h>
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
    KeyListOption nextCandidateKey{
        this,
        "NextCandidateKey",
        _("Next candidate key"),
        {Key(FcitxKey_space), Key(FcitxKey_Tab), Key(FcitxKey_Down),
         Key(FcitxKey_n, KeyState::Ctrl)},
        KeyListConstrain({KeyConstrainFlag::AllowModifierLess})};
    KeyListOption prevCandidateKey{
        this,
        "PrevCandidateKey",
        _("Previous candidate key"),
        {Key(FcitxKey_Tab, KeyState::Shift), Key(FcitxKey_ISO_Left_Tab),
         Key(FcitxKey_ISO_Left_Tab, KeyState::Shift), Key(FcitxKey_Up),
         Key(FcitxKey_p, KeyState::Ctrl)},
        KeyListConstrain({KeyConstrainFlag::AllowModifierLess})};
    Option<bool> wrapCandidates{
        this, "WrapCandidates",
        _("Wrap from the last candidate to the first and back"), true};
    Option<bool> rewriteOnSelection{
        this, "RewriteOnSelection",
        _("Rewrite when the hotkey is pressed over a selection"), true};
    Option<bool> showSource{this, "ShowSource",
                            _("Show where each candidate came from"), true};
    Option<bool> showInterim{this, "ShowInterim",
                             _("Show the text heard so far while recording"),
                             true};
    Option<HotkeyMode> mode{this, "Mode", _("Mode"), HotkeyMode::TapOrHold};
    Option<int, IntConstrain> tapMilliseconds{
        this, "TapMilliseconds",
        _("Release within this time to keep recording (TapOrHold)"), 300,
        IntConstrain(50, 2000)};
    // The read is synchronous on fcitx5's event loop: input waits up to this
    // long while a slow PRIMARY owner answers.
    Option<int, IntConstrain> primaryTimeoutMilliseconds{
        this, "PrimaryTimeoutMilliseconds",
        _("Wait this long for the selection's owner to hand over PRIMARY"), 500,
        IntConstrain(50, 5000)};);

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
// How long before the last unreported caret move, or the last surrounding text
// report, PRIMARY may have changed and still be this field's selection.
constexpr uint64_t kPrimaryLeadUsec = 300'000;
constexpr uint32_t kPrimaryMaxWords = 4 * 1024 * 1024;
constexpr size_t kContextBeforeChars = 500;
constexpr size_t kContextAfterChars = 200;
constexpr size_t kCandidateHeadChars = 40;
constexpr size_t kInterimTailChars = 40;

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
  // The text heard so far while recording; never logged.
  std::string heard = {};
};
struct Recording : Session {
  bool latched;
};
struct Transcribing : Session {};
struct Shown {
  std::string text;
  std::string label;
};
struct Choosing : Session {
  std::vector<Shown> candidates;
  size_t index = 0;
  std::string notice;
  bool asked = false;
  size_t pending = 0;
  bool advance = false;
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

// What reading PRIMARY gave: its text, or why it is not used.
struct PrimaryRead {
  std::string text;
  std::string refusal; // empty when PRIMARY was read
};

PrimaryRead primaryText(std::string text) {
  if (text.empty()) {
    return {{}, "PRIMARY is empty"};
  }
  if (!fcitx::utf8::validate(text)) {
    return {{}, "PRIMARY is not UTF-8"};
  }
  return {std::move(text), {}};
}

// Reads PRIMARY at once on a connection of its own. fcitx5's xcb module reads
// a selection only in the background and at most 1024 bytes of it, and its
// event loop must not see these replies. A connection per read keeps a reply
// that comes after the deadline from answering the next read.
class PrimaryReader {
public:
  PrimaryReader(const std::string &display, int timeoutMs)
      : conn_(xcb_connect(display.c_str(), &screen_)), timeoutMs_(timeoutMs),
        deadline_(fcitx::now(CLOCK_MONOTONIC) + timeoutMs * 1000ULL) {}
  ~PrimaryReader() { xcb_disconnect(conn_); }
  PrimaryReader(const PrimaryReader &) = delete;
  PrimaryReader &operator=(const PrimaryReader &) = delete;

  PrimaryRead read() {
    if (xcb_connection_has_error(conn_)) {
      return {{}, "the X display could not be opened"};
    }
    if (!open()) {
      return {{}, "the X display gave no screen"};
    }
    const auto targets = convert(atoms_.targets);
    if (!targets) {
      return {{}, refusal_};
    }
    bool utf8 = false, string = false, hint = false;
    const auto *atoms = reinterpret_cast<const xcb_atom_t *>(targets->data());
    for (size_t i = 0; i < targets->size() / sizeof(xcb_atom_t); ++i) {
      utf8 = utf8 || atoms[i] == atoms_.utf8;
      string = string || atoms[i] == XCB_ATOM_STRING;
      hint = hint || (atoms_.hint != XCB_ATOM_NONE && atoms[i] == atoms_.hint);
    }
    if (!utf8 && !string) {
      return {{}, "PRIMARY offers no text"};
    }
    // Password managers mark a secret this way; fcitx5's clipboard does the
    // same check.
    if (hint) {
      const auto value = convert(atoms_.hint);
      if (!value) {
        return {{}, refusal_};
      }
      if (*value == "secret") {
        return {{}, "PRIMARY holds a password"};
      }
    }
    auto text = convert(utf8 ? atoms_.utf8 : xcb_atom_t{XCB_ATOM_STRING});
    if (!text) {
      return {{}, refusal_};
    }
    return primaryText(std::move(*text));
  }

private:
  struct Atoms {
    xcb_atom_t targets, utf8, incr, hint, property;
  };

  bool open() {
    auto screens = xcb_setup_roots_iterator(xcb_get_setup(conn_));
    for (int i = 0; i < screen_ && screens.rem; ++i) {
      xcb_screen_next(&screens);
    }
    if (!screens.rem) {
      return false;
    }
    window_ = xcb_generate_id(conn_);
    xcb_create_window(conn_, XCB_COPY_FROM_PARENT, window_, screens.data->root,
                      0, 0, 1, 1, 0, XCB_WINDOW_CLASS_INPUT_ONLY,
                      XCB_COPY_FROM_PARENT, 0, nullptr);
    const char *names[] = {"TARGETS", "UTF8_STRING", "INCR",
                           "x-kde-passwordManagerHint", "SSTT_PRIMARY"};
    xcb_intern_atom_cookie_t cookies[std::size(names)];
    for (size_t i = 0; i < std::size(names); ++i) {
      cookies[i] = xcb_intern_atom(conn_, i == 3, strlen(names[i]), names[i]);
    }
    xcb_atom_t got[std::size(names)];
    for (size_t i = 0; i < std::size(names); ++i) {
      auto *reply = xcb_intern_atom_reply(conn_, cookies[i], nullptr);
      got[i] = reply ? reply->atom : xcb_atom_t{XCB_ATOM_NONE};
      free(reply);
    }
    atoms_ = {got[0], got[1], got[2], got[3], got[4]};
    return true;
  }

  // The selection converted to target, or nothing with refusal_ set.
  std::optional<std::string> convert(xcb_atom_t target) {
    xcb_convert_selection(conn_, window_, XCB_ATOM_PRIMARY, target,
                          atoms_.property, XCB_CURRENT_TIME);
    xcb_flush(conn_);
    auto *notify = waitForNotify();
    if (!notify) {
      refusal_ =
          "PRIMARY did not answer within " + std::to_string(timeoutMs_) + " ms";
      return std::nullopt;
    }
    const bool converted = notify->property != XCB_ATOM_NONE;
    free(notify);
    if (!converted) {
      refusal_ = "PRIMARY could not be converted (its owner no longer offers "
                 "the text)";
      return std::nullopt;
    }
    auto *reply = xcb_get_property_reply(
        conn_,
        xcb_get_property(conn_, true, window_, atoms_.property,
                         XCB_GET_PROPERTY_TYPE_ANY, 0, kPrimaryMaxWords),
        nullptr);
    if (!reply || reply->type == atoms_.incr || reply->bytes_after > 0) {
      free(reply);
      refusal_ = "PRIMARY is too large to read at once";
      return std::nullopt;
    }
    std::string value(static_cast<const char *>(xcb_get_property_value(reply)),
                      xcb_get_property_value_length(reply));
    free(reply);
    return value;
  }

  xcb_selection_notify_event_t *waitForNotify() {
    for (;;) {
      while (auto *event = xcb_poll_for_event(conn_)) {
        if ((event->response_type & 0x7f) == XCB_SELECTION_NOTIFY) {
          return reinterpret_cast<xcb_selection_notify_event_t *>(event);
        }
        free(event);
      }
      const auto now = fcitx::now(CLOCK_MONOTONIC);
      if (xcb_connection_has_error(conn_) || now >= deadline_) {
        return nullptr;
      }
      pollfd fd{xcb_get_file_descriptor(conn_), POLLIN, 0};
      poll(&fd, 1, static_cast<int>((deadline_ - now + 999) / 1000));
    }
  }

  int screen_ = 0;
  xcb_connection_t *conn_;
  int timeoutMs_;
  uint64_t deadline_;
  xcb_window_t window_ = XCB_NONE;
  Atoms atoms_{};
  std::string refusal_;
};

// PRIMARY through ext-data-control-v1, on a Wayland connection of its own.
// wlroots compositors (labwc) hand a native Wayland app's PRIMARY to XWayland
// but refuse to convert it while a Wayland window has focus.
class WaylandPrimary {
public:
  // Nothing when there is no Wayland display or it offers no data control.
  static std::unique_ptr<WaylandPrimary>
  connect(fcitx::EventLoop &loop, std::function<void()> changed) {
    auto *display = wl_display_connect(nullptr);
    if (!display) {
      return nullptr;
    }
    std::unique_ptr<WaylandPrimary> self(
        new WaylandPrimary(display, std::move(changed)));
    auto *registry = wl_display_get_registry(display);
    wl_registry_add_listener(registry, &kRegistry, self.get());
    wl_display_roundtrip(display);
    wl_registry_destroy(registry);
    if (!self->manager_ || !self->seat_) {
      return nullptr;
    }
    self->device_ = ext_data_control_manager_v1_get_data_device(self->manager_,
                                                                self->seat_);
    ext_data_control_device_v1_add_listener(self->device_, &kDevice,
                                            self.get());
    wl_display_flush(display);
    auto *raw = self.get();
    self->io_ = loop.addIOEvent(
        wl_display_get_fd(display),
        {fcitx::IOEventFlag::In, fcitx::IOEventFlag::Err,
         fcitx::IOEventFlag::Hup},
        [raw](fcitx::EventSourceIO *source, int, fcitx::IOEventFlags) {
          if (wl_display_dispatch(raw->display_) < 0) {
            SSTT_LOG() << "the Wayland connection for PRIMARY broke";
            source->setEnabled(false);
          }
          return true;
        });
    return self;
  }

  ~WaylandPrimary() {
    io_.reset();
    primary_.reset();
    incoming_.reset();
    if (device_) {
      ext_data_control_device_v1_destroy(device_);
    }
    if (manager_) {
      ext_data_control_manager_v1_destroy(manager_);
    }
    if (seat_) {
      wl_seat_destroy(seat_);
    }
    wl_display_disconnect(display_);
  }
  WaylandPrimary(const WaylandPrimary &) = delete;
  WaylandPrimary &operator=(const WaylandPrimary &) = delete;

  PrimaryRead read(int timeoutMs) {
    timeoutMs_ = timeoutMs;
    if (!primary_) {
      return {{}, "nothing holds PRIMARY"};
    }
    const auto offers = [this](std::string_view mime) {
      return std::ranges::find(primary_->mimes, mime) != primary_->mimes.end();
    };
    const char *mime = nullptr;
    for (const char *text :
         {"text/plain;charset=utf-8", "UTF8_STRING", "text/plain"}) {
      if (!mime && offers(text)) {
        mime = text;
      }
    }
    if (!mime) {
      return {{}, "PRIMARY offers no text"};
    }
    const auto deadline = fcitx::now(CLOCK_MONOTONIC) + timeoutMs * 1000ULL;
    // Password managers mark a secret this way; fcitx5's clipboard does the
    // same check.
    if (offers(kPasswordHint)) {
      const auto hint = receive(kPasswordHint, deadline);
      if (!hint) {
        return {{}, refusal_};
      }
      if (*hint == "secret") {
        return {{}, "PRIMARY holds a password"};
      }
    }
    auto text = receive(mime, deadline);
    if (!text) {
      return {{}, refusal_};
    }
    return primaryText(std::move(*text));
  }

private:
  static constexpr const char *kPasswordHint = "x-kde-passwordManagerHint";

  struct Offer {
    ext_data_control_offer_v1 *proxy;
    std::vector<std::string> mimes;
    ~Offer() { ext_data_control_offer_v1_destroy(proxy); }
  };

  WaylandPrimary(wl_display *display, std::function<void()> changed)
      : display_(display), changed_(std::move(changed)) {}

  // The offer's data in mime, or nothing with refusal_ set.
  std::optional<std::string> receive(const char *mime, uint64_t deadline) {
    int fds[2];
    if (pipe2(fds, O_CLOEXEC) != 0) {
      refusal_ = "no pipe could be made to read PRIMARY";
      return std::nullopt;
    }
    fcitx::UnixFD in = fcitx::UnixFD::own(fds[0]);
    ext_data_control_offer_v1_receive(primary_->proxy, mime, fds[1]);
    close(fds[1]);
    wl_display_flush(display_);
    std::string value;
    char buffer[65536];
    for (;;) {
      const auto now = fcitx::now(CLOCK_MONOTONIC);
      if (now >= deadline) {
        refusal_ = "PRIMARY did not answer within " +
                   std::to_string(timeoutMs_) + " ms";
        return std::nullopt;
      }
      pollfd fd{in.fd(), POLLIN, 0};
      if (poll(&fd, 1, static_cast<int>((deadline - now + 999) / 1000)) <= 0) {
        continue;
      }
      const auto n = ::read(in.fd(), buffer, sizeof(buffer));
      if (n == 0) {
        return value;
      }
      if (n < 0) {
        if (errno == EINTR) {
          continue;
        }
        refusal_ = "PRIMARY could not be read";
        return std::nullopt;
      }
      value.append(buffer, n);
      if (value.size() > kPrimaryMaxWords * 4) {
        refusal_ = "PRIMARY is over 16 MiB";
        return std::nullopt;
      }
    }
  }

  static const wl_registry_listener kRegistry;
  static const ext_data_control_offer_v1_listener kOffer;
  static const ext_data_control_device_v1_listener kDevice;

  wl_display *display_;
  std::function<void()> changed_;
  ext_data_control_manager_v1 *manager_ = nullptr;
  wl_seat *seat_ = nullptr;
  ext_data_control_device_v1 *device_ = nullptr;
  std::unique_ptr<Offer> incoming_, primary_;
  std::unique_ptr<fcitx::EventSourceIO> io_;
  int timeoutMs_ = 0;
  std::string refusal_;
};

const wl_registry_listener WaylandPrimary::kRegistry{
    .global =
        [](void *data, wl_registry *registry, uint32_t name,
           const char *interface, uint32_t) {
          auto *self = static_cast<WaylandPrimary *>(data);
          if (!self->manager_ &&
              strcmp(interface, ext_data_control_manager_v1_interface.name) ==
                  0) {
            self->manager_ =
                static_cast<ext_data_control_manager_v1 *>(wl_registry_bind(
                    registry, name, &ext_data_control_manager_v1_interface, 1));
          } else if (!self->seat_ &&
                     strcmp(interface, wl_seat_interface.name) == 0) {
            self->seat_ = static_cast<wl_seat *>(
                wl_registry_bind(registry, name, &wl_seat_interface, 1));
          }
        },
    .global_remove = [](void *, wl_registry *, uint32_t) {},
};

const ext_data_control_offer_v1_listener WaylandPrimary::kOffer{
    .offer =
        [](void *data, ext_data_control_offer_v1 *, const char *mime) {
          static_cast<Offer *>(data)->mimes.emplace_back(mime);
        },
};

// Each offer comes as data_offer and its mime types, then selection (the
// clipboard, not used) or primary_selection names it.
const ext_data_control_device_v1_listener WaylandPrimary::kDevice{
    .data_offer =
        [](void *data, ext_data_control_device_v1 *,
           ext_data_control_offer_v1 *proxy) {
          auto *self = static_cast<WaylandPrimary *>(data);
          self->incoming_.reset(new Offer{proxy, {}});
          ext_data_control_offer_v1_add_listener(proxy, &kOffer,
                                                 self->incoming_.get());
        },
    .selection =
        [](void *data, ext_data_control_device_v1 *,
           ext_data_control_offer_v1 *) {
          static_cast<WaylandPrimary *>(data)->incoming_.reset();
        },
    .finished =
        [](void *data, ext_data_control_device_v1 *) {
          auto *self = static_cast<WaylandPrimary *>(data);
          SSTT_LOG() << "the compositor ended data control; PRIMARY is lost";
          self->primary_.reset();
          ext_data_control_device_v1_destroy(self->device_);
          self->device_ = nullptr;
        },
    .primary_selection =
        [](void *data, ext_data_control_device_v1 *,
           ext_data_control_offer_v1 *proxy) {
          auto *self = static_cast<WaylandPrimary *>(data);
          self->primary_ = proxy ? std::move(self->incoming_) : nullptr;
          SSTT_DEBUG() << "PRIMARY changed, offering "
                       << (self->primary_ ? self->primary_->mimes
                                          : std::vector<std::string>{});
          self->changed_();
        },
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

// The state text, then the last characters of what was heard so far.
std::string withHeard(const std::string &state, const std::string &heard) {
  const size_t length = fcitx::utf8::length(heard);
  if (length == 0) {
    return state;
  }
  if (length <= kInterimTailChars) {
    return state + " " + heard;
  }
  return state + " …" + charSlice(heard, length - kInterimTailChars, length);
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
  Candidate(Sstt *owner, size_t index, const std::string &label,
            const std::string &comment)
      : fcitx::CandidateWord(fcitx::Text(label)), owner_(owner), index_(index) {
    if (!comment.empty()) {
      setComment(fcitx::Text(comment));
    }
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

    interimMatch_ =
        bus_->addMatch(fcitx::dbus::MatchRule("", kPath, kInterface, "Interim"),
                       [this](fcitx::dbus::Message &msg) {
                         if (!fromDaemon(msg)) {
                           return true;
                         }
                         uint64_t session = 0;
                         std::string stable, tail;
                         msg >> session >> stable >> tail;
                         onInterim(session, std::move(stable), std::move(tail));
                         return true;
                       });
    candidatesMatch_ = bus_->addMatch(
        fcitx::dbus::MatchRule("", kPath, kInterface, "Candidates"),
        [this](fcitx::dbus::Message &msg) {
          if (!fromDaemon(msg)) {
            return true;
          }
          uint64_t session = 0;
          std::vector<fcitx::dbus::DBusStruct<std::string, std::string>>
              received;
          msg >> session >> received;
          std::vector<Shown> candidates;
          for (auto &entry : received) {
            auto &[text, label] = entry.data();
            candidates.push_back({std::move(text), std::move(label)});
          }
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
    labelMatch_ =
        bus_->addMatch(fcitx::dbus::MatchRule("", kPath, kInterface, "Label"),
                       [this](fcitx::dbus::Message &msg) {
                         if (!fromDaemon(msg)) {
                           return true;
                         }
                         uint64_t session = 0;
                         uint32_t index = 0;
                         std::string label;
                         msg >> session >> index >> label;
                         onLabel(session, index, std::move(label));
                         return true;
                       });
    pendingMatch_ =
        bus_->addMatch(fcitx::dbus::MatchRule("", kPath, kInterface, "Pending"),
                       [this](fcitx::dbus::Message &msg) {
                         if (!fromDaemon(msg)) {
                           return true;
                         }
                         uint64_t session = 0;
                         uint32_t pending = 0;
                         msg >> session >> pending;
                         onPending(session, pending);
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
    const auto text = choosing->candidates[index].text;
    const auto kind = choosing->kind;
    auto msg = call("Choose", id);
    msg << static_cast<uint32_t>(index);
    msg.send();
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
    ignorePrimaryUntilChanged("PRIMARY has not changed since the last commit");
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
                 << " primary_timeout_ms="
                 << *config_.primaryTimeoutMilliseconds
                 << " hotkey=" << fcitx::Key::keyListToString(*config_.hotkey)
                 << " rewrite_hotkey="
                 << fcitx::Key::keyListToString(*config_.rewriteHotkey)
                 << " rewrite_on_selection="
                 << (*config_.rewriteOnSelection ? "on" : "off")
                 << " show_source=" << (*config_.showSource ? "on" : "off")
                 << " show_interim=" << (*config_.showInterim ? "on" : "off")
                 << " wrap=" << (*config_.wrapCandidates ? "on" : "off")
                 << " next="
                 << fcitx::Key::keyListToString(*config_.nextCandidateKey)
                 << " prev="
                 << fcitx::Key::keyListToString(*config_.prevCandidateKey);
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
      const auto selection = selectionOf(ic);
      if (rewriteKey && !selection) {
        showAux(ic, "書き換えるには、先に範囲を選んでください", true);
        return;
      }
      startRecording(ic, rewriteKey, selection);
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
    if (isSym(key, {FcitxKey_Return, FcitxKey_KP_Enter})) {
      choose(choosing.index);
    } else if (key.checkKeyList(*config_.prevCandidateKey)) {
      move(choosing, -1);
    } else if (key.checkKeyList(*config_.nextCandidateKey)) {
      forward(choosing);
    } else if (const int digit = digitOf(key); digit >= 0) {
      choose(static_cast<size_t>(digit));
    }
  }

  // The first forward move of a dictation asks for the other transcriptions. At
  // the last candidate it then waits for them instead of doing nothing.
  void forward(Choosing &choosing) {
    auto *ic = choosing.ic.get();
    if (!ic) {
      return;
    }
    const bool dictation = std::holds_alternative<Dictate>(choosing.kind);
    const bool asking = dictation && !choosing.asked;
    if (asking) {
      choosing.asked = true;
      call("More", choosing.id).send();
    }
    const bool last = choosing.index + 1 >= choosing.candidates.size();
    if (dictation && last && (asking || choosing.pending > 0)) {
      choosing.advance = true;
      render(ic, choosing, true);
      return;
    }
    move(choosing, 1);
  }

  void move(Choosing &choosing, int step) {
    auto *ic = choosing.ic.get();
    if (!ic) {
      return;
    }
    choosing.advance = false;
    const auto count = static_cast<int>(choosing.candidates.size());
    if (count == 0) {
      return;
    }
    const auto target = static_cast<int>(choosing.index) + step;
    const auto next = *config_.wrapCandidates
                          ? (target + count) % count
                          : std::clamp(target, 0, count - 1);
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
    if (!echo) {
      reportedAt_ = fcitx::now(CLOCK_MONOTONIC);
    }
    if (surrounding.cursor() != surrounding.anchor()) {
      boundsReported_ = ic->watch();
    }
  }

  void onFocusIn(fcitx::InputContext *ic) {
    surroundingUpdated_ = {};
    reportedSinceFocus_ = {};
    boundsReported_ = {};
    distrusted_ = "the field has not reported its surrounding text since focus";
    ignorePrimaryUntilChanged("PRIMARY has not changed since focus");
    caret_ = ic->cursorRect();
    caretReported_ = true;
    resetByPointer_ = false;
  }

  // GNOME Text Editor never reports a mouse or Ctrl+A selection as surrounding
  // text, and GTK3 reports no selection bounds, but GNOME hands the selection
  // to the XWayland PRIMARY. fcitx5's xcb module tells when it changes; it is
  // read when it is needed, as gedit stops offering the text after a click
  // without telling. Where the compositor offers data control, PRIMARY comes
  // from it instead.
  void watchPrimary() {
    wlPrimary_ = WaylandPrimary::connect(instance_->eventLoop(), [this] {
      primaryChangedAt_ = fcitx::now(CLOCK_MONOTONIC);
    });
    if (wlPrimary_) {
      SSTT_DEBUG() << "watching PRIMARY through ext-data-control-v1";
      return;
    }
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
              });
          SSTT_DEBUG() << "watching PRIMARY on " << name;
        });
  }

  // PRIMARY is one for the whole desktop and may still hold text that this
  // field no longer selects, so only a change after focus and after our own
  // commit counts.
  void ignorePrimaryUntilChanged(const char *why) {
    primaryIgnoredSince_ = fcitx::now(CLOCK_MONOTONIC);
    primaryUnchanged_ = why;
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
    if (surroundingUpdated_.get() != ic) {
      // A drag changes PRIMARY just before its last caret move and a
      // double-click just after it. Qt and Chromium keep PRIMARY when a click
      // removes the selection, so a PRIMARY older than the last move is stale.
      return primaryOf(ic, distrusted_,
                       primaryChangedAt_ + kPrimaryLeadUsec >= caretMovedAt_
                           ? nullptr
                           : "PRIMARY changed over 300 ms before the last "
                             "unreported caret move, so it is an old "
                             "selection");
    }
    const char *missing = nullptr;
    if (!surrounding.isValid()) {
      SSTT_DEBUG() << "no selection: the surrounding text is not valid";
      return std::nullopt;
    }
    if (surrounding.cursor() == surrounding.anchor()) {
      missing = "the cursor equals the anchor";
    } else if (surrounding.selectedText().empty()) {
      missing = "the selected text is empty";
    }
    if (missing) {
      // GTK3 reports cursor and anchor at the same place over a selection, so
      // PRIMARY counts if it changed after, or at most 300 ms before, the last
      // report. Firefox reports a drag at its press and changes PRIMARY at
      // the release.
      return primaryOf(
          ic, missing,
          boundsReported_.get() == ic ? "the field reports its selection bounds"
          : primaryChangedAt_ + kPrimaryLeadUsec < reportedAt_
              ? "PRIMARY changed over 300 ms before the last surrounding text "
                "report, so it is an old selection"
              : nullptr);
    }
    auto text = surrounding.selectedText();
    const auto low = std::min(surrounding.cursor(), surrounding.anchor());
    const auto high = std::max(surrounding.cursor(), surrounding.anchor());
    return Selection{std::move(text),
                     low == 0 ||
                         high >= fcitx::utf8::length(surrounding.text())};
  }

  // PRIMARY as this field's selection, read now. `why` says why the surrounding
  // text gave none, `stale` why PRIMARY is too old, if it is.
  std::optional<Selection> primaryOf(fcitx::InputContext *ic, const char *why,
                                     const char *stale) const {
    const char *unused = stale;
    std::string refused;
    if (reportedSinceFocus_.get() != ic) {
      unused = "the field has never reported itself, so PRIMARY is not used";
    } else if (primaryChangedAt_ <= primaryIgnoredSince_) {
      unused = primaryUnchanged_;
    } else if (!unused) {
      const int timeout = *config_.primaryTimeoutMilliseconds;
      auto read = wlPrimary_ ? wlPrimary_->read(timeout)
                             : PrimaryReader(xcbDisplay_, timeout).read();
      if (read.refusal.empty()) {
        SSTT_DEBUG() << "selection taken from PRIMARY (" << why << ")";
        return Selection{std::move(read.text), false};
      }
      refused = std::move(read.refusal);
      unused = refused.c_str();
    }
    SSTT_DEBUG() << "no selection: " << why << "; " << unused;
    return std::nullopt;
  }

  void startRecording(fcitx::InputContext *ic, bool rewriteKey,
                      const std::optional<Selection> &selection) {
    const auto id = nextSession_++;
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
    } else if (*config_.showInterim) {
      context.emplace_back("interim", fcitx::dbus::Variant(true));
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
    Transcribing transcribing{{recording->ic, id, recording->kind}};
    transcribing.heard = std::move(recording->heard);
    state_ = std::move(transcribing);
    if (ic) {
      showState(ic, "文字起こし中…", std::get<Transcribing>(state_).heard);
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

  void onInterim(uint64_t session, std::string stable, std::string tail) {
    auto *current = active();
    if (!current || current->id != session || !current->ic.get() ||
        std::holds_alternative<Choosing>(state_)) {
      return;
    }
    current->heard = std::move(stable) + std::move(tail);
    SSTT_DEBUG() << "session " << session << ": interim shown ("
                 << fcitx::utf8::length(current->heard) << " chars)";
    showAux(current->ic.get(),
            withHeard(std::holds_alternative<Recording>(state_)
                          ? "録音中…"
                          : "文字起こし中…",
                      current->heard),
            false, true);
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

  void onCandidates(uint64_t session, std::vector<Shown> candidates) {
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

  void onLabel(uint64_t session, uint32_t index, std::string label) {
    auto *choosing = std::get_if<Choosing>(&state_);
    if (!choosing || choosing->id != session ||
        index >= choosing->candidates.size() || !choosing->ic.get()) {
      return;
    }
    choosing->candidates[index].label = std::move(label);
    render(choosing->ic.get(), *choosing,
           choosing->ic.get()->inputPanel().candidateList() != nullptr);
  }

  void onPending(uint64_t session, uint32_t pending) {
    auto *choosing = std::get_if<Choosing>(&state_);
    if (!choosing || choosing->id != session) {
      return;
    }
    choosing->pending = pending;
    if (pending == 0 && choosing->advance) {
      choosing->advance = false;
      if (auto *ic = choosing->ic.get()) {
        render(ic, *choosing, ic->inputPanel().candidateList() != nullptr);
      }
    }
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

  void append(Choosing &choosing, std::vector<Shown> candidates) {
    auto *ic = choosing.ic.get();
    if (!ic || candidates.empty()) {
      return;
    }
    const auto first = choosing.candidates.size();
    for (auto &candidate : candidates) {
      choosing.candidates.push_back(std::move(candidate));
    }
    if (choosing.advance) {
      choosing.index = first;
      choosing.advance = false;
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
    const bool showSource = *config_.showSource;
    if (showSource) {
      for (size_t i = 0; i < count; ++i) {
        if (!choosing.candidates[i].label.empty()) {
          SSTT_DEBUG() << "session " << choosing.id << ": candidate " << i + 1
                       << " from " << choosing.candidates[i].label;
        }
      }
    }
    if (count > 1) {
      aux += std::string(aux.empty() ? "" : " ") +
             std::to_string(choosing.index + 1) + "/" + std::to_string(count);
    }
    if (showSource && !choosing.candidates[choosing.index].label.empty()) {
      aux += std::string(aux.empty() ? "" : " ") +
             choosing.candidates[choosing.index].label;
    }
    if (!choosing.notice.empty()) {
      aux += std::string(aux.empty() ? "" : " ") + choosing.notice;
    }
    if (choosing.advance) {
      aux += std::string(aux.empty() ? "" : " ") +
             "（ほかの文字起こしを待っています）";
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
                                rewrite ? displayOf(choosing.candidates[i].text)
                                        : choosing.candidates[i].text,
                                showSource ? choosing.candidates[i].label
                                           : std::string());
      }
      list->setGlobalCursorIndex(static_cast<int>(choosing.index));
      panel.setCandidateList(std::move(list));
    }
    if (!windowOnly(choosing.kind)) {
      const auto &current = choosing.candidates[choosing.index].text;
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
      showState(ic, loading ? "録音中…（モデルを読み込み中）" : "録音中…",
                current->heard);
    } else if (std::holds_alternative<Transcribing>(state_)) {
      showState(ic, loading ? "モデルを読み込み中…" : "文字起こし中…",
                current->heard);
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

  // The state text is logged; what was heard is not.
  void showState(fcitx::InputContext *ic, const std::string &state,
                 const std::string &heard) {
    SSTT_DEBUG() << "aux: " << state;
    showAux(ic, withHeard(state, heard), false, true);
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
  fcitx::TrackableObjectReference<fcitx::InputContext> boundsReported_;
  std::unique_ptr<WaylandPrimary> wlPrimary_;
  fcitx::AddonInstance *xcb_ = nullptr;
  std::string xcbDisplay_;
  std::unique_ptr<fcitx::HandlerTableEntry<fcitx::XCBConnectionCreated>>
      xcbCreated_;
  std::unique_ptr<fcitx::HandlerTableEntry<fcitx::XCBSelectionNotifyCallback>>
      primaryWatch_;
  uint64_t primaryChangedAt_ = 0;
  uint64_t primaryIgnoredSince_ = 0;
  const char *primaryUnchanged_ = "PRIMARY has not changed since focus";
  uint64_t caretMovedAt_ = 0;
  uint64_t reportedAt_ = 0;
  std::unique_ptr<fcitx::dbus::Slot> candidatesMatch_, loadingMatch_,
      failedMatch_, noticeMatch_, pendingMatch_, transcribingMatch_,
      instructionMatch_, labelMatch_, interimMatch_, startSlot_, stopSlot_;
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
