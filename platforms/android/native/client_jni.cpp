#include "JniCallbacks.h"
#include "koe_host_api.h"

#include <array>
#include <cstdint>
#include <cstring>
#include <jni.h>
#include <limits>
#include <memory>
#include <mutex>
#include <string>
#include <unordered_map>
#include <vector>

#ifdef __ANDROID__
#include <android/log.h>
#endif

namespace {

constexpr size_t kMaxIdentifierBytes = 64 * 1024;
constexpr size_t kMaxCommandJsonBytes = 2 * 1024 * 1024;
constexpr size_t kMaxBleChunkBytes = 1024 * 1024;
constexpr size_t kMaxDjiUsbPacketBytes = 1024;
constexpr jint kMaxPcmSamples = 8192;
constexpr uint32_t kPcmStatusRejected = 2;
constexpr jsize kPcmReceiptLength = 8;
constexpr jsize kPlaybackReceiptLength = 7;

static_assert(sizeof(jshort) == sizeof(int16_t),
              "JNI jshort must match int16_t");

void log_bridge_error(const char *message) noexcept {
#ifdef __ANDROID__
  __android_log_print(ANDROID_LOG_ERROR, "KoeNativeBridge", "%s", message);
#else
  (void)message;
#endif
}

class SessionContextRegistry {
 public:
  void insert(uint64_t handle, void *context) {
    std::lock_guard<std::mutex> lock(mutex_);
    entries_[handle] = context;
  }

  void *take(uint64_t handle) noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    const auto it = entries_.find(handle);
    if (it == entries_.end()) {
      return nullptr;
    }
    void *context = it->second;
    entries_.erase(it);
    return context;
  }

 private:
  std::mutex mutex_;
  std::unordered_map<uint64_t, void *> entries_;
};

SessionContextRegistry &session_contexts() {
  static SessionContextRegistry registry;
  return registry;
}

struct WakeupSlot {
  std::mutex op_mutex;
  void *context = nullptr;
  bool retired = false;
};

class WakeupContextRegistry {
 public:
  std::shared_ptr<WakeupSlot> get_or_create(uint64_t handle) {
    std::lock_guard<std::mutex> lock(map_mutex_);
    auto &slot = entries_[handle];
    if (slot == nullptr) {
      slot = std::make_shared<WakeupSlot>();
    }
    return slot;
  }

  std::shared_ptr<WakeupSlot> take(uint64_t handle) noexcept {
    std::lock_guard<std::mutex> lock(map_mutex_);
    const auto it = entries_.find(handle);
    if (it == entries_.end()) {
      return nullptr;
    }
    auto slot = std::move(it->second);
    entries_.erase(it);
    return slot;
  }

  void erase_if_same(uint64_t handle,
                     const std::shared_ptr<WakeupSlot> &slot) noexcept {
    std::lock_guard<std::mutex> lock(map_mutex_);
    const auto it = entries_.find(handle);
    if (it != entries_.end() && it->second == slot) {
      entries_.erase(it);
    }
  }

 private:
  std::mutex map_mutex_;
  std::unordered_map<uint64_t, std::shared_ptr<WakeupSlot>> entries_;
};

WakeupContextRegistry &wakeup_contexts() {
  static WakeupContextRegistry registry;
  return registry;
}

template <size_t InlineCap>
class SmallUtf8CStr {
 public:
  bool read(JNIEnv *env, jbyteArray array, size_t max_bytes) {
    if (env == nullptr || array == nullptr) {
      return false;
    }
    const jsize raw_len = env->GetArrayLength(array);
    if (env->ExceptionCheck()) {
      env->ExceptionClear();
      return false;
    }
    if (raw_len < 0 || static_cast<size_t>(raw_len) > max_bytes) {
      return false;
    }
    const size_t len = static_cast<size_t>(raw_len);
    char *data = inline_.data();
    if (len > InlineCap) {
      overflow_.resize(len);
      data = overflow_.data();
    } else {
      overflow_.clear();
      data[len] = '\0';
    }
    if (len > 0) {
      env->GetByteArrayRegion(array, 0, raw_len,
                              reinterpret_cast<jbyte *>(data));
      if (env->ExceptionCheck()) {
        env->ExceptionClear();
        return false;
      }
    }
    return std::memchr(data, '\0', len) == nullptr;
  }

  const char *c_str() const {
    return overflow_.empty() ? inline_.data() : overflow_.c_str();
  }

 private:
  std::array<char, InlineCap + 1> inline_;
  std::string overflow_;
};

jbyteArray owned_cstr_to_byte_array(JNIEnv *env, char *rust_str) {
  if (rust_str == nullptr) {
    return nullptr;
  }
  struct StringGuard {
    char *ptr;
    ~StringGuard() { koe_host_string_free(ptr); }
  } guard{rust_str};

  const size_t len = std::strlen(rust_str);
  if (len > static_cast<size_t>(std::numeric_limits<jsize>::max())) {
    return nullptr;
  }
  jbyteArray out = env->NewByteArray(static_cast<jsize>(len));
  if (out == nullptr || env->ExceptionCheck()) {
    return nullptr;
  }
  if (len > 0) {
    env->SetByteArrayRegion(out, 0, static_cast<jsize>(len),
                            reinterpret_cast<const jbyte *>(rust_str));
    if (env->ExceptionCheck()) {
      return nullptr;
    }
  }
  return out;
}

jbyteArray owned_bytes_to_byte_array(JNIEnv *env, KoeOwnedBytes bytes) {
  struct BytesGuard {
    KoeOwnedBytes owned;
    ~BytesGuard() { koe_host_bytes_free(owned); }
  } guard{bytes};

  if (bytes.ptr == nullptr || bytes.len == 0) {
    jbyteArray empty = env->NewByteArray(0);
    if (empty == nullptr || env->ExceptionCheck()) {
      return nullptr;
    }
    return empty;
  }
  if (bytes.len > static_cast<size_t>(std::numeric_limits<jsize>::max())) {
    return nullptr;
  }
  jbyteArray out = env->NewByteArray(static_cast<jsize>(bytes.len));
  if (out == nullptr || env->ExceptionCheck()) {
    return nullptr;
  }
  env->SetByteArrayRegion(out, 0, static_cast<jsize>(bytes.len),
                          reinterpret_cast<const jbyte *>(bytes.ptr));
  if (env->ExceptionCheck()) {
    return nullptr;
  }
  return out;
}

bool valid_receipt_output(JNIEnv *env, jlongArray out, jsize required) {
  if (out == nullptr) {
    return false;
  }
  const jsize length = env->GetArrayLength(out);
  if (env->ExceptionCheck()) {
    env->ExceptionClear();
    return false;
  }
  return length >= required;
}

jboolean write_receipt(JNIEnv *env, jlongArray out,
                       const KoePcmReceipt &receipt) {
  const jlong values[kPcmReceiptLength] = {
      static_cast<jlong>(receipt.generation),
      static_cast<jlong>(receipt.prev_generation),
      static_cast<jlong>(receipt.next_sequence),
      static_cast<jlong>(receipt.duration_ms),
      static_cast<jlong>(receipt.now_epoch_sec),
      static_cast<jlong>(receipt.level_milli),
      static_cast<jlong>(receipt.status),
      receipt.needs_full_snapshot ? 1 : 0,
  };
  env->SetLongArrayRegion(out, 0, kPcmReceiptLength, values);
  if (env->ExceptionCheck()) {
    env->ExceptionClear();
    return JNI_FALSE;
  }
  return JNI_TRUE;
}

jboolean write_receipt(JNIEnv *env, jlongArray out,
                       const KoePlaybackReceipt &receipt) {
  const jlong values[kPlaybackReceiptLength] = {
      static_cast<jlong>(receipt.generation),
      static_cast<jlong>(receipt.prev_generation),
      static_cast<jlong>(receipt.position_ms),
      static_cast<jlong>(receipt.now_epoch_sec),
      receipt.is_playing ? 1 : 0,
      receipt.applied ? 1 : 0,
      receipt.needs_full_snapshot ? 1 : 0,
  };
  env->SetLongArrayRegion(out, 0, kPlaybackReceiptLength, values);
  if (env->ExceptionCheck()) {
    env->ExceptionClear();
    return JNI_FALSE;
  }
  return JNI_TRUE;
}

jlong ingest_bounded_bytes_jni(
    JNIEnv *env, jlong handle, jbyteArray bytes, jlong nowEpochSec,
    size_t max_bytes,
    uint64_t (*ingest_fn)(uint64_t, const uint8_t *, size_t, uint64_t),
    const char *error_message) {
  if (env == nullptr || bytes == nullptr || handle <= 0 || nowEpochSec < 0) {
    return 0;
  }
  try {
    const jsize raw_len = env->GetArrayLength(bytes);
    if (env->ExceptionCheck()) {
      env->ExceptionClear();
      return 0;
    }
    if (raw_len < 0 || static_cast<size_t>(raw_len) > max_bytes) {
      return 0;
    }
    if (raw_len == 0) {
      return static_cast<jlong>(ingest_fn(
          static_cast<uint64_t>(handle), nullptr, 0,
          static_cast<uint64_t>(nowEpochSec)));
    }
    const size_t len = static_cast<size_t>(raw_len);
    std::array<uint8_t, 2048> inline_buffer;
    std::vector<uint8_t> overflow;
    uint8_t *data = inline_buffer.data();
    if (len > inline_buffer.size()) {
      overflow.resize(len);
      data = overflow.data();
    }
    env->GetByteArrayRegion(bytes, 0, raw_len, reinterpret_cast<jbyte *>(data));
    if (env->ExceptionCheck()) {
      env->ExceptionClear();
      return 0;
    }
    return static_cast<jlong>(ingest_fn(
        static_cast<uint64_t>(handle), data, len,
        static_cast<uint64_t>(nowEpochSec)));
  } catch (...) {
    log_bridge_error(error_message);
    return 0;
  }
}

KoePcmReceipt ingest_pcm_jni(
    JNIEnv *env, jlong handle, jbyteArray recordId,
    jbyteArray sessionId, jbyteArray lane, jlong sequence, jlong epoch,
    jlong capturedStartNs, jboolean hasTiming, jshortArray samples,
    jint sampleCount, jlong lastProjectedNowSec, jlong nowEpochSec) noexcept {
  const KoePcmReceipt rejected{0, 0, 0, 0, 0, 0, kPcmStatusRejected, true, {0}};
  if (handle <= 0 || sequence < 0 || epoch < 0 || capturedStartNs < 0 ||
      lastProjectedNowSec < 0 || nowEpochSec < 0 || sampleCount < 0 ||
      sampleCount > kMaxPcmSamples) {
    return rejected;
  }
  try {
    SmallUtf8CStr<256> rec_id;
    SmallUtf8CStr<256> ses_id;
    SmallUtf8CStr<256> lane_name;
    if (!rec_id.read(env, recordId, kMaxIdentifierBytes) ||
        !ses_id.read(env, sessionId, kMaxIdentifierBytes) ||
        !lane_name.read(env, lane, kMaxIdentifierBytes)) {
      return rejected;
    }
    if (sampleCount > 0) {
      if (samples == nullptr) {
        return rejected;
      }
      const jsize arr_len = env->GetArrayLength(samples);
      if (env->ExceptionCheck()) {
        env->ExceptionClear();
        return rejected;
      }
      if (arr_len < sampleCount) {
        return rejected;
      }
    }

    std::array<int16_t, static_cast<size_t>(kMaxPcmSamples)> pcm_buffer;
    const int16_t *pcm_ptr = nullptr;
    if (sampleCount > 0) {
      env->GetShortArrayRegion(samples, 0, sampleCount,
                               reinterpret_cast<jshort *>(pcm_buffer.data()));
      if (env->ExceptionCheck()) {
        env->ExceptionClear();
        return rejected;
      }
      pcm_ptr = pcm_buffer.data();
    }

    return koe_host_session_ingest_pcm(
        static_cast<uint64_t>(handle), rec_id.c_str(), ses_id.c_str(),
        lane_name.c_str(), static_cast<uint64_t>(sequence),
        static_cast<uint64_t>(epoch), static_cast<uint64_t>(capturedStartNs),
        hasTiming == JNI_TRUE, pcm_ptr, static_cast<size_t>(sampleCount),
        static_cast<uint64_t>(lastProjectedNowSec),
        static_cast<uint64_t>(nowEpochSec));
  } catch (...) {
    log_bridge_error("nativeSessionIngestPcm failed");
    return rejected;
  }
}

KoePlaybackReceipt report_playback_progress_jni(
    JNIEnv *env, jlong handle, jbyteArray recordId, jlong requestId,
    jlong positionMs, jboolean isPlaying, jlong lastProjectedNowSec,
    jlong nowEpochSec) noexcept {
  const KoePlaybackReceipt empty{};
  if (handle <= 0 || requestId < 0 || positionMs < 0 ||
      lastProjectedNowSec < 0 || nowEpochSec < 0) {
    return empty;
  }
  try {
    SmallUtf8CStr<256> rec_id;
    if (!rec_id.read(env, recordId, kMaxIdentifierBytes)) {
      return empty;
    }
    return koe_host_session_report_playback_progress(
        static_cast<uint64_t>(handle), rec_id.c_str(),
        static_cast<uint64_t>(requestId), static_cast<uint64_t>(positionMs),
        isPlaying == JNI_TRUE, static_cast<uint64_t>(lastProjectedNowSec),
        static_cast<uint64_t>(nowEpochSec));
  } catch (...) {
    log_bridge_error("nativeSessionReportPlaybackProgress failed");
    return empty;
  }
}

}  // namespace

extern "C" {

static int32_t koe_credential_trampoline(void *context, uint32_t operation,
                                         const char *reference,
                                         const char *value, char *output,
                                         size_t capacity) {
  return koe::android::credential_callback(context, operation, reference, value,
                                           output, capacity);
}

static void koe_wakeup_trampoline(void *context) {
  koe::android::wakeup_callback(context);
}

JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM *vm, void *) {
  if (vm == nullptr) {
    log_bridge_error("JNI_OnLoad received null JavaVM");
    return JNI_ERR;
  }
  koe::android::remember_java_vm(vm);
  return JNI_VERSION_1_6;
}

JNIEXPORT jint JNICALL
Java_com_semanticcraft_koe_bridge_KoeNativeBridge_nativeApiVersion(JNIEnv *,
                                                                   jclass) {
  return static_cast<jint>(koe_host_api_version());
}

JNIEXPORT jlong JNICALL
Java_com_semanticcraft_koe_bridge_KoeNativeBridge_nativeSessionCreate(
    JNIEnv *env, jclass, jbyteArray directoryUtf8) {
  try {
    SmallUtf8CStr<256> directory;
    if (!directory.read(env, directoryUtf8, kMaxIdentifierBytes) ||
        directory.c_str()[0] == '\0') {
      return 0;
    }
    return static_cast<jlong>(koe_host_session_create(directory.c_str()));
  } catch (...) {
    log_bridge_error("nativeSessionCreate failed");
    return 0;
  }
}

JNIEXPORT jlong JNICALL
Java_com_semanticcraft_koe_bridge_KoeNativeBridge_nativeSessionCreateWithCredentials(
    JNIEnv *env, jclass, jbyteArray directoryUtf8, jobject credentialBridge,
    jboolean isolated) {
  try {
    SmallUtf8CStr<256> directory;
    if (!directory.read(env, directoryUtf8, kMaxIdentifierBytes) ||
        directory.c_str()[0] == '\0') {
      return 0;
    }
    void *context =
        koe::android::credential_bridge_create(env, credentialBridge);
    if (context == nullptr) {
      log_bridge_error("credential bridge initialization failed");
      return 0;
    }
    const uint64_t handle = koe_host_session_create_with_credentials(
        directory.c_str(), &koe_credential_trampoline, context,
        isolated == JNI_TRUE);
    if (handle == 0) {
      koe::android::credential_bridge_destroy(context);
      return 0;
    }
    try {
      session_contexts().insert(handle, context);
    } catch (...) {
      koe_host_session_destroy(handle);
      koe::android::credential_bridge_destroy(context);
      log_bridge_error("session context registration failed");
      return 0;
    }
    return static_cast<jlong>(handle);
  } catch (...) {
    log_bridge_error("nativeSessionCreateWithCredentials failed");
    return 0;
  }
}

JNIEXPORT jboolean JNICALL
Java_com_semanticcraft_koe_bridge_KoeNativeBridge_nativeSessionDestroy(
    JNIEnv *, jclass, jlong handle) {
  if (handle <= 0 || koe::android::is_in_host_callback()) {
    return JNI_FALSE;
  }
  try {
    const auto session_handle = static_cast<uint64_t>(handle);
    // Destroy the Rust session first so worker threads and wakeup callbacks stop before releasing JNI state.
    const bool destroyed = koe_host_session_destroy(session_handle);
    if (destroyed) {
      if (void *context = session_contexts().take(session_handle);
          context != nullptr) {
        koe::android::credential_bridge_destroy(context);
      }
      if (auto slot = wakeup_contexts().take(session_handle);
          slot != nullptr) {
        void *wakeup_ctx = nullptr;
        {
          std::lock_guard<std::mutex> lock(slot->op_mutex);
          slot->retired = true;
          wakeup_ctx = slot->context;
          slot->context = nullptr;
        }
        koe::android::wakeup_bridge_destroy(wakeup_ctx);
      }
    }
    return destroyed ? JNI_TRUE : JNI_FALSE;
  } catch (...) {
    log_bridge_error("nativeSessionDestroy failed");
    return JNI_FALSE;
  }
}

JNIEXPORT jlong JNICALL
Java_com_semanticcraft_koe_bridge_KoeNativeBridge_nativeSessionGeneration(
    JNIEnv *, jclass, jlong handle) {
  if (handle <= 0) {
    return 0;
  }
  return static_cast<jlong>(
      koe_host_session_generation(static_cast<uint64_t>(handle)));
}

JNIEXPORT jbyteArray JNICALL
Java_com_semanticcraft_koe_bridge_KoeNativeBridge_nativeSessionSnapshotJson(
    JNIEnv *env, jclass, jlong handle, jlong nowEpochSec) {
  if (handle <= 0 || nowEpochSec < 0) {
    return nullptr;
  }
  char *json = koe_host_session_snapshot_json(
      static_cast<uint64_t>(handle), static_cast<uint64_t>(nowEpochSec));
  return owned_cstr_to_byte_array(env, json);
}

JNIEXPORT jbyteArray JNICALL
Java_com_semanticcraft_koe_bridge_KoeNativeBridge_nativeSessionExportDiagnosticsJson(
    JNIEnv *env, jclass, jlong handle, jlong nowEpochSec) {
  if (handle <= 0 || nowEpochSec < 0) {
    return nullptr;
  }
  char *json = koe_host_session_export_diagnostics_json(
      static_cast<uint64_t>(handle), static_cast<uint64_t>(nowEpochSec));
  return owned_cstr_to_byte_array(env, json);
}

JNIEXPORT jbyteArray JNICALL
Java_com_semanticcraft_koe_bridge_KoeNativeBridge_nativeSessionDispatchJson(
    JNIEnv *env, jclass, jlong handle, jbyteArray commandUtf8,
    jlong nowEpochSec) {
  if (handle <= 0 || nowEpochSec < 0) {
    return nullptr;
  }
  try {
    SmallUtf8CStr<1024> command;
    if (!command.read(env, commandUtf8, kMaxCommandJsonBytes)) {
      return nullptr;
    }
    char *json = koe_host_session_dispatch_json(
        static_cast<uint64_t>(handle), command.c_str(),
        static_cast<uint64_t>(nowEpochSec));
    return owned_cstr_to_byte_array(env, json);
  } catch (...) {
    log_bridge_error("nativeSessionDispatchJson failed");
    return nullptr;
  }
}

JNIEXPORT jlong JNICALL
Java_com_semanticcraft_koe_bridge_KoeNativeBridge_nativeSessionIngestBle(
    JNIEnv *env, jclass, jlong handle, jbyteArray bytes, jlong nowEpochSec) {
  return ingest_bounded_bytes_jni(
      env, handle, bytes, nowEpochSec, kMaxBleChunkBytes,
      &koe_host_session_ingest_ble, "nativeSessionIngestBle failed");
}

JNIEXPORT jlong JNICALL
Java_com_semanticcraft_koe_bridge_KoeNativeBridge_nativeSessionIngestDjiUsb(
    JNIEnv *env, jclass, jlong handle, jbyteArray bytes, jlong nowEpochSec) {
  return ingest_bounded_bytes_jni(
      env, handle, bytes, nowEpochSec, kMaxDjiUsbPacketBytes,
      &koe_host_session_ingest_dji_usb, "nativeSessionIngestDjiUsb failed");
}

JNIEXPORT jlongArray JNICALL
Java_com_semanticcraft_koe_bridge_KoeNativeBridge_nativeSessionIngestPcm(
    JNIEnv *env, jclass, jlong handle, jbyteArray recordId,
    jbyteArray sessionId, jbyteArray lane, jlong sequence, jlong epoch,
    jlong capturedStartNs, jboolean hasTiming, jshortArray samples,
    jint sampleCount, jlong lastProjectedNowSec, jlong nowEpochSec) {
  jlongArray out = env->NewLongArray(kPcmReceiptLength);
  if (out == nullptr || env->ExceptionCheck()) {
    return nullptr;
  }
  const auto receipt = ingest_pcm_jni(
      env, handle, recordId, sessionId, lane, sequence, epoch, capturedStartNs,
      hasTiming, samples, sampleCount, lastProjectedNowSec, nowEpochSec);
  return write_receipt(env, out, receipt) ? out : nullptr;
}

JNIEXPORT jboolean JNICALL
Java_com_semanticcraft_koe_bridge_KoeNativeBridge_nativeSessionIngestPcmInto(
    JNIEnv *env, jclass, jlong handle, jbyteArray recordId,
    jbyteArray sessionId, jbyteArray lane, jlong sequence, jlong epoch,
    jlong capturedStartNs, jboolean hasTiming, jshortArray samples,
    jint sampleCount, jlong lastProjectedNowSec, jlong nowEpochSec,
    jlongArray outReceipt) {
  if (!valid_receipt_output(env, outReceipt, kPcmReceiptLength)) {
    return JNI_FALSE;
  }
  const auto receipt = ingest_pcm_jni(
      env, handle, recordId, sessionId, lane, sequence, epoch, capturedStartNs,
      hasTiming, samples, sampleCount, lastProjectedNowSec, nowEpochSec);
  return write_receipt(env, outReceipt, receipt);
}

JNIEXPORT jlongArray JNICALL
Java_com_semanticcraft_koe_bridge_KoeNativeBridge_nativeSessionReportPlaybackProgress(
    JNIEnv *env, jclass, jlong handle, jbyteArray recordId, jlong requestId,
    jlong positionMs, jboolean isPlaying, jlong lastProjectedNowSec,
    jlong nowEpochSec) {
  jlongArray out = env->NewLongArray(kPlaybackReceiptLength);
  if (out == nullptr || env->ExceptionCheck()) {
    return nullptr;
  }
  const auto receipt = report_playback_progress_jni(
      env, handle, recordId, requestId, positionMs, isPlaying,
      lastProjectedNowSec, nowEpochSec);
  return write_receipt(env, out, receipt) ? out : nullptr;
}

JNIEXPORT jboolean JNICALL
Java_com_semanticcraft_koe_bridge_KoeNativeBridge_nativeSessionReportPlaybackProgressInto(
    JNIEnv *env, jclass, jlong handle, jbyteArray recordId, jlong requestId,
    jlong positionMs, jboolean isPlaying, jlong lastProjectedNowSec,
    jlong nowEpochSec, jlongArray outReceipt) {
  if (!valid_receipt_output(env, outReceipt, kPlaybackReceiptLength)) {
    return JNI_FALSE;
  }
  const auto receipt = report_playback_progress_jni(
      env, handle, recordId, requestId, positionMs, isPlaying,
      lastProjectedNowSec, nowEpochSec);
  return write_receipt(env, outReceipt, receipt);
}

JNIEXPORT jbyteArray JNICALL
Java_com_semanticcraft_koe_bridge_KoeNativeBridge_nativeSessionDrainBleTx(
    JNIEnv *env, jclass, jlong handle) {
  if (handle <= 0) {
    return owned_bytes_to_byte_array(env, KoeOwnedBytes{});
  }
  return owned_bytes_to_byte_array(
      env, koe_host_session_drain_ble_tx(static_cast<uint64_t>(handle)));
}

JNIEXPORT jbyteArray JNICALL
Java_com_semanticcraft_koe_bridge_KoeNativeBridge_nativeSessionDrainLocalAsr(
    JNIEnv *env, jclass, jlong handle) {
  if (handle <= 0) {
    return owned_bytes_to_byte_array(env, KoeOwnedBytes{});
  }
  return owned_bytes_to_byte_array(
      env, koe_host_session_drain_local_asr(static_cast<uint64_t>(handle)));
}

JNIEXPORT jlong JNICALL
Java_com_semanticcraft_koe_bridge_KoeNativeBridge_nativeSessionPollTimers(
    JNIEnv *, jclass, jlong handle, jlong elapsedMs, jlong nowEpochSec) {
  if (handle <= 0 || elapsedMs < 0 || nowEpochSec < 0) {
    return 0;
  }
  return static_cast<jlong>(koe_host_session_poll_timers(
      static_cast<uint64_t>(handle), static_cast<uint64_t>(elapsedMs),
      static_cast<uint64_t>(nowEpochSec)));
}

JNIEXPORT jboolean JNICALL
Java_com_semanticcraft_koe_bridge_KoeNativeBridge_nativeSessionSetWakeupCallback(
    JNIEnv *env, jclass, jlong handle, jobject bridge) {
  if (handle <= 0 || koe::android::is_in_host_callback()) {
    return JNI_FALSE;
  }
  void *new_ctx = nullptr;
  if (bridge != nullptr) {
    new_ctx = koe::android::wakeup_bridge_create(env, bridge);
    if (new_ctx == nullptr) {
      log_bridge_error("wakeup bridge initialization failed");
      return JNI_FALSE;
    }
  }
  try {
    const auto session_handle = static_cast<uint64_t>(handle);
    void *old_ctx = nullptr;
    bool ok = false;
    while (true) {
      auto slot = wakeup_contexts().get_or_create(session_handle);
      std::lock_guard<std::mutex> lock(slot->op_mutex);
      if (slot->retired) {
        continue;
      }
      // Rust swaps the wakeup callback under RwLock::write(), so once this
      // returns no thread can invoke the previous context again.
      ok = koe_host_session_set_wakeup_callback(
          session_handle, new_ctx != nullptr ? &koe_wakeup_trampoline : nullptr,
          new_ctx);
      if (ok) {
        old_ctx = slot->context;
        slot->context = new_ctx;
      } else if (slot->context == nullptr) {
        slot->retired = true;
        wakeup_contexts().erase_if_same(session_handle, slot);
      }
      break;
    }
    if (!ok) {
      koe::android::wakeup_bridge_destroy(new_ctx);
      return JNI_FALSE;
    }
    koe::android::wakeup_bridge_destroy(old_ctx);
    return JNI_TRUE;
  } catch (...) {
    koe::android::wakeup_bridge_destroy(new_ctx);
    log_bridge_error("nativeSessionSetWakeupCallback failed");
    return JNI_FALSE;
  }
}

JNIEXPORT jlong JNICALL
Java_com_semanticcraft_koe_bridge_KoeNativeBridge_nativeSessionNextTimerDelayMs(
    JNIEnv *, jclass, jlong handle, jlong nowEpochSec) {
  if (handle <= 0) {
    return -1;
  }
  const uint64_t epoch =
      nowEpochSec <= 0 ? 0ULL : static_cast<uint64_t>(nowEpochSec);
  return static_cast<jlong>(
      koe_host_session_next_timer_delay_ms(static_cast<uint64_t>(handle), epoch));
}

}  // extern "C"
