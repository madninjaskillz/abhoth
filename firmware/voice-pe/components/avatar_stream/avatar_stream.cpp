#include "avatar_stream.h"

#ifdef USE_ESP32

#include <cstring>

#include "esphome/components/json/json_util.h"
#include "esphome/components/network/util.h"
#include "esphome/core/log.h"

namespace esphome::avatar_stream {

static const char *const TAG = "avatar_stream";

// 1 s of 16 kHz mono s16le up; 4 s of reply down (the server sends a sentence at a time).
static constexpr size_t MIC_BUFFER = 32000;
static constexpr size_t PLAY_BUFFER = 24000 * 2 * 4;
static constexpr size_t SEND_CHUNK = 1280;  // 40 ms
static constexpr size_t PLAY_CHUNK = 2048;

void AvatarStream::setup() {
  this->mic_buffer_ = ring_buffer::RingBuffer::create(MIC_BUFFER);
  this->play_buffer_ = ring_buffer::RingBuffer::create(PLAY_BUFFER);
  this->text_queue_ = xQueueCreate(8, sizeof(std::string *));
  if (!this->mic_buffer_ || !this->play_buffer_ || this->text_queue_ == nullptr) {
    ESP_LOGE(TAG, "Could not allocate the audio buffers");
    this->mark_failed();
    return;
  }
  this->mic_source_->add_data_callback([this](const microphone::AudioCapture &capture) {
    // the mic task: never block, never keep audio when it is not going anywhere
    if (!this->connected_.load() || this->muted_.load() || this->receiving_.load())
      return;
    this->mic_buffer_->write(capture.data.data(), capture.data.size());
  });
}

void AvatarStream::dump_config() {
  ESP_LOGCONFIG(TAG, "Avatar stream:\n  Enabled at boot: %s", YESNO(this->want_enabled_));
  // the URL holds the avatar's key: never logged
}

void AvatarStream::set_enabled(bool enabled) {
  this->want_enabled_ = enabled;
}

void AvatarStream::set_muted(bool muted) {
  this->muted_ = muted;
  if (muted) {
    this->mic_buffer_->reset();
  }
  this->send_json_(muted ? R"({"type":"mute","muted":true})" : R"({"type":"mute","muted":false})");
  if (muted)
    this->set_state_("muted");
}

void AvatarStream::stop_reply() {
  this->send_json_(R"({"type":"stop"})");
  this->play_buffer_->reset();
  this->end_playback_ = true;
}

void AvatarStream::set_state_(const std::string &s) {
  if (s == this->state_)
    return;
  this->state_ = s;
  this->state_trigger_.trigger(s);
}

void AvatarStream::send_json_(const std::string &json) {
  if (this->client_ != nullptr && this->connected_.load()) {
    esp_websocket_client_send_text(this->client_, json.c_str(), json.size(), pdMS_TO_TICKS(100));
  }
}

void AvatarStream::start_client_() {
  esp_websocket_client_config_t cfg{};
  cfg.uri = this->url_.c_str();
  cfg.reconnect_timeout_ms = 3000;
  cfg.network_timeout_ms = 5000;
  cfg.buffer_size = 4096;
  cfg.task_stack = 6144;
  cfg.ping_interval_sec = 10;
  this->client_ = esp_websocket_client_init(&cfg);
  if (this->client_ == nullptr) {
    ESP_LOGE(TAG, "WebSocket client init failed");
    return;
  }
  esp_websocket_register_events(this->client_, WEBSOCKET_EVENT_ANY, &AvatarStream::ws_event_, this);
  esp_websocket_client_start(this->client_);
  this->mic_source_->start();
  this->running_ = true;
  ESP_LOGI(TAG, "Streaming to the avatar");
}

void AvatarStream::stop_client_() {
  this->mic_source_->stop();
  if (this->client_ != nullptr) {
    esp_websocket_client_close(this->client_, pdMS_TO_TICKS(1000));
    esp_websocket_client_destroy(this->client_);
    this->client_ = nullptr;
  }
  this->connected_ = false;
  this->running_ = false;
  this->mic_buffer_->reset();
  this->play_buffer_->reset();
  this->set_state_("idle");
  ESP_LOGI(TAG, "Stopped streaming");
}

void AvatarStream::ws_event_(void *arg, esp_event_base_t base, int32_t id, void *event_data) {
  auto *self = static_cast<AvatarStream *>(arg);
  auto *d = static_cast<esp_websocket_event_data_t *>(event_data);
  switch (id) {
    case WEBSOCKET_EVENT_CONNECTED:
      self->connected_ = true;
      break;
    case WEBSOCKET_EVENT_DISCONNECTED:
    case WEBSOCKET_EVENT_CLOSED:
    case WEBSOCKET_EVENT_ERROR:
      self->connected_ = false;
      self->receiving_ = false;
      break;
    case WEBSOCKET_EVENT_DATA: {
      if (d->op_code == 0x2 || (d->op_code == 0x0 && self->text_partial_.empty())) {
        // reply PCM: straight to the play buffer (waits a little when the speaker is behind)
        if (d->data_len > 0)
          self->play_buffer_->write_without_replacement(d->data_ptr, d->data_len, pdMS_TO_TICKS(200));
      } else if (d->op_code == 0x1 || d->op_code == 0x0) {
        self->text_partial_.append(d->data_ptr, d->data_len);
        if (d->payload_offset + d->data_len >= d->payload_len) {
          auto *s = new std::string(std::move(self->text_partial_));
          self->text_partial_.clear();
          if (xQueueSend(self->text_queue_, &s, 0) != pdTRUE)
            delete s;
        }
      }
      break;
    }
    default:
      break;
  }
}

void AvatarStream::handle_text_(const std::string &text) {
  std::string type, st;
  uint32_t rate = 0;
  int channels = 1, width = 2;
  json::parse_json(text, [&](JsonObject root) -> bool {
    type = root["type"] | "";
    st = root["state"] | "";
    rate = root["rate"] | 0;
    channels = root["channels"] | 1;
    width = root["width"] | 2;
    return true;
  });
  if (type == "state") {
    if (st == "thinking" || st == "speaking")
      this->receiving_ = true;
    if (!this->muted_.load() || st == "muted")
      this->set_state_(st);
  } else if (type == "audio-start") {
    this->reply_rate_ = rate > 0 ? rate : 24000;
    this->reply_channels_ = channels;
    this->reply_width_ = width;
    this->receiving_ = true;
    this->start_playback_ = true;
  } else if (type == "audio-end") {
    this->end_playback_ = true;
  } else if (type == "turn") {
    ESP_LOGD(TAG, "Turn: %s", text.c_str());
  }
}

void AvatarStream::loop() {
  if (this->want_enabled_ && !this->running_ && network::is_connected()) {
    this->start_client_();
  } else if (!this->want_enabled_ && this->running_) {
    this->stop_client_();
    return;
  }
  if (!this->running_)
    return;

  bool c = this->connected_.load();
  if (c != this->was_connected_.load()) {
    this->was_connected_ = c;
    if (c) {
      std::string hello = std::string(R"({"type":"hello","rate":16000,"muted":)") +
                          (this->muted_.load() ? "true" : "false") + "}";
      this->send_json_(hello);
      this->connected_trigger_.trigger();
    } else {
      this->mic_buffer_->reset();
      this->disconnected_trigger_.trigger();
      this->set_state_("offline");
    }
  }

  std::string *msg = nullptr;
  while (xQueueReceive(this->text_queue_, &msg, 0) == pdTRUE) {
    this->handle_text_(*msg);
    delete msg;
  }

  // mic up, 40 ms at a time
  uint8_t buf[SEND_CHUNK];
  while (c && this->mic_buffer_->available() >= SEND_CHUNK) {
    size_t n = this->mic_buffer_->read(buf, SEND_CHUNK, 0);
    if (n == 0)
      break;
    if (esp_websocket_client_send_bin(this->client_, reinterpret_cast<const char *>(buf), n, pdMS_TO_TICKS(20)) < 0)
      break;
  }

  // reply down
  if (this->start_playback_.exchange(false)) {
    this->speaker_->set_audio_stream_info(
        audio::AudioStreamInfo(this->reply_width_ * 8, this->reply_channels_, this->reply_rate_));
    this->speaker_->start();
    this->playing_ = true;
    this->reply_ended_ = false;
  }
  if (this->end_playback_.exchange(false))
    this->reply_ended_ = true;
  if (this->playing_) {
    uint8_t pbuf[PLAY_CHUNK];
    while (true) {
      size_t avail = this->play_buffer_->available();
      if (avail == 0)
        break;
      size_t n = this->play_buffer_->read(pbuf, std::min(avail, PLAY_CHUNK), 0);
      size_t w = this->speaker_->play(pbuf, n, 0);
      if (w < n) {
        // the speaker is full: keep the rest for the next loop
        // (put back at the front is not possible; hold it with a short blocking play)
        this->speaker_->play(pbuf + w, n - w, pdMS_TO_TICKS(50));
        break;
      }
    }
    if (this->reply_ended_ && this->play_buffer_->available() == 0 && !this->speaker_->has_buffered_data()) {
      this->speaker_->finish();
      this->playing_ = false;
      this->receiving_ = false;
      this->reply_ended_ = false;
    }
  }
}

}  // namespace esphome::avatar_stream

#endif  // USE_ESP32
