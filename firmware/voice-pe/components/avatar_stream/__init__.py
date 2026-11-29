"""avatar_stream: the Voice PE as a thin client of a Nyarlathotep avatar (AVATARS.md 10).

The microphone streams to `GET /avatars/<id>/stream` (a WebSocket, the avatar's key) and the
reply's PCM plays on a speaker. Name detection, the follow-up window and always-listening are
all on the server; unaddressed audio is dropped there, never kept. The component only
streams, plays, honours the hardware mute and reports the server's state for the LED ring.

    avatar_stream:
      id: avatar
      url: !secret avatar_stream_url   # ws://router:8010/avatars/den/stream?key=nya_...
      microphone:
        microphone: i2s_mics
        channels: 0
      speaker: announcement_resampling_speaker
      on_state:
        - lambda: ESP_LOGD("avatar", "state %s", x.c_str());
"""

from esphome import automation
import esphome.codegen as cg
from esphome.components import esp32, microphone, speaker
import esphome.config_validation as cv
from esphome.const import CONF_ID, CONF_MICROPHONE, CONF_SPEAKER, CONF_URL

CODEOWNERS = []
DEPENDENCIES = ["esp32", "network"]
AUTO_LOAD = ["json", "ring_buffer", "audio"]

CONF_ON_STATE = "on_state"
CONF_ON_CONNECTED = "on_connected"
CONF_ON_DISCONNECTED = "on_disconnected"
CONF_START_ENABLED = "start_enabled"

avatar_stream_ns = cg.esphome_ns.namespace("avatar_stream")
AvatarStream = avatar_stream_ns.class_("AvatarStream", cg.Component)

CONFIG_SCHEMA = cv.Schema(
    {
        cv.GenerateID(): cv.declare_id(AvatarStream),
        cv.Required(CONF_URL): cv.string_strict,
        cv.Optional(CONF_MICROPHONE, default={}): microphone.microphone_source_schema(
            min_bits_per_sample=16,
            max_bits_per_sample=16,
            min_channels=1,
            max_channels=1,
        ),
        cv.Required(CONF_SPEAKER): cv.use_id(speaker.Speaker),
        cv.Optional(CONF_START_ENABLED, default=False): cv.boolean,
        cv.Optional(CONF_ON_STATE): automation.validate_automation(single=True),
        cv.Optional(CONF_ON_CONNECTED): automation.validate_automation(single=True),
        cv.Optional(CONF_ON_DISCONNECTED): automation.validate_automation(single=True),
    }
).extend(cv.COMPONENT_SCHEMA)

FINAL_VALIDATE_SCHEMA = cv.Schema(
    {
        cv.Optional(CONF_MICROPHONE): microphone.final_validate_microphone_source_schema(
            "avatar_stream", sample_rate=16000
        ),
    },
    extra=cv.ALLOW_EXTRA,
)


async def to_code(config):
    var = cg.new_Pvariable(config[CONF_ID])
    await cg.register_component(var, config)
    cg.add(var.set_url(config[CONF_URL]))
    mic_source = await microphone.microphone_source_to_code(config[CONF_MICROPHONE])
    cg.add(var.set_microphone_source(mic_source))
    spk = await cg.get_variable(config[CONF_SPEAKER])
    cg.add(var.set_speaker(spk))
    cg.add(var.set_enabled_at_boot(config[CONF_START_ENABLED]))
    if CONF_ON_STATE in config:
        await automation.build_automation(
            var.get_state_trigger(), [(cg.std_string, "x")], config[CONF_ON_STATE]
        )
    if CONF_ON_CONNECTED in config:
        await automation.build_automation(
            var.get_connected_trigger(), [], config[CONF_ON_CONNECTED]
        )
    if CONF_ON_DISCONNECTED in config:
        await automation.build_automation(
            var.get_disconnected_trigger(), [], config[CONF_ON_DISCONNECTED]
        )
    esp32.add_idf_component(name="espressif/esp_websocket_client", ref=">=1.6.1")
    esp32.request_tls()
