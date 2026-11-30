#pragma once

#ifdef USE_ESP32

#include <atomic>
#include <memory>
#include <string>

#include "esphome/core/automation.h"
#include "esphome/core/component.h"
#include "esphome/components/microphone/microphone_source.h"
#include "esphome/components/ring_buffer/ring_buffer.h"
#include "esphome/components/speaker/speaker.h"

#include <esp_websocket_client.h>
#include <freertos/FreeRTOS.h>
#include <freertos/queue.h>

namespace esphome::avatar_stream {

/// The Voice PE as a thin client of an avatar: mic PCM up a WebSocket, reply PCM back to a
/// speaker. Everything that decides (VAD, the name, the follow-up window) is on the server.
class AvatarStream : public Component {
 public:
  void setup() override;
  void loop() override;
  void dump_config() override;
  float get_setup_priority() const override { return setup_priority::AFTER_WIFI; }

  void set_url(const std::string &url) { this->url_ = url; }
  void set_microphone_source(microphone::MicrophoneSource *s) { this->mic_source_ = s; }
  void set_speaker(speaker::Speaker *s) { this->speaker_ = s; }
  void set_enabled_at_boot(bool b) { this->want_enabled_ = b; }

  /// Stream to the avatar (true) or not (false: the stock voice assistant can run).
  void set_enabled(bool enabled);
  bool is_enabled() const { return this->want_enabled_; }
  /// The hardware mute: nothing is sent while muted, and the server is told.
  void set_muted(bool muted);
  /// The button: stop the reply that is playing (and close the follow-up window).
  void stop_reply();
  bool is_connected() const { return this->connected_.load(); }
  bool is_playing() const { return this->playing_; }
  const std::string &get_state() const { return this->state_; }

  Trigger<std::string> *get_state_trigger() { return &this->state_trigger_; }
  Trigger<> *get_connected_trigger() { return &this->connected_trigger_; }
  Trigger<> *get_disconnected_trigger() { return &this->disconnected_trigger_; }

 protected:
  static void ws_event_(void *arg, esp_event_base_t base, int32_t id, void *data);
  void handle_text_(const std::string &text);
  void send_json_(const std::string &json);
  void start_client_();
  void stop_client_();
  void set_state_(const std::string &s);

  std::string url_;
  microphone::MicrophoneSource *mic_source_{nullptr};
  speaker::Speaker *speaker_{nullptr};

  esp_websocket_client_handle_t client_{nullptr};
  std::atomic<bool> connected_{false};
  std::atomic<bool> was_connected_{false};
  bool want_enabled_{false};
  bool running_{false};
  std::atomic<bool> muted_{false};
  /// Set while a reply is coming in or playing: the mic is not sent meanwhile.
  std::atomic<bool> receiving_{false};
  bool playing_{false};
  bool reply_ended_{false};
  std::string state_{"idle"};

  /// Mic PCM waiting to go (written on the mic task, read in loop()).
  std::unique_ptr<ring_buffer::RingBuffer> mic_buffer_;
  /// Reply PCM waiting for the speaker (written on the WebSocket task).
  std::unique_ptr<ring_buffer::RingBuffer> play_buffer_;
  /// Text frames, whole, from the WebSocket task to loop().
  QueueHandle_t text_queue_{nullptr};
  std::string text_partial_;
  uint32_t reply_rate_{24000};
  uint8_t reply_channels_{1};
  uint8_t reply_width_{2};
  // reply audio read from the play buffer that the speaker has not taken yet (it takes nothing
  // while it starts up): played on the next loop, never dropped
  uint8_t pending_[2048];
  size_t pending_len_{0};
  size_t pending_off_{0};
  // per reply, for the log: what came in, what fitted in the play buffer, what the speaker took
  std::atomic<uint32_t> got_bytes_{0};
  std::atomic<uint32_t> kept_bytes_{0};
  uint32_t played_bytes_{0};
  std::atomic<bool> start_playback_{false};
  std::atomic<bool> end_playback_{false};

  Trigger<std::string> state_trigger_;
  Trigger<> connected_trigger_;
  Trigger<> disconnected_trigger_;
};

}  // namespace esphome::avatar_stream

#endif  // USE_ESP32
