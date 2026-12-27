package com.uulan.app.media

import android.graphics.SurfaceTexture
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.view.Surface
import java.nio.ByteBuffer
import java.util.concurrent.ConcurrentHashMap

data class CodecEntry(
    val name: String,
    val encoder: Boolean = false,
    val alias: Boolean = false,
    val secure: Boolean = false,
    val hardware: Boolean? = null,
    val softwareOnly: Boolean? = null,
    val lowLatency: Boolean = false,
    val sizeSupported: Boolean = true,
)

enum class Fault {
    StartFailed,
    CodecError,
    NoPicture,
    Stuck,
    Reclaimed,
}

enum class Cutover { Keep, Rebuild }

data class Configured(val codec: Int, val width: Int, val height: Int)

data class VendorKey(val name: String, val value: Int)

enum class Setup { Full, Standard, Plain }

data class DeviceCodecSummary(
    val h264Decoder: String?,
    val h264LowLatency: Boolean,
    val h264MaxRealTime: String,
    val hevcDecoder: String?,
    val hevcLowLatency: Boolean,
    val hevcMaxRealTime: String,
    val hevcAvailable: Boolean,
    val hevc444Available: Boolean = false,
)

object Decoders {
    private val KNOWN_BAD = setOf("omx.qcom.video.decoder.hevcswvdec")

    fun isKnownBad(name: String): Boolean = name.lowercase() in KNOWN_BAD

    fun isSystemSoftware(name: String): Boolean {
        val n = name.lowercase()
        return n.startsWith("c2.android.") || n.startsWith("omx.google.")
    }

    fun softwareByName(name: String): Boolean {
        val n = name.lowercase()
        return n.startsWith("omx.google.") || n.startsWith("c2.android.") || n.startsWith("c2.google.") ||
            n.startsWith("omx.ffmpeg.") || n.contains(".sw.") || n.endsWith(".sw") ||
            n.contains("swvdec") || (!n.startsWith("omx.") && !n.startsWith("c2."))
    }

    fun isHardware(entry: CodecEntry): Boolean = when (val hardware = entry.hardware) {
        null -> !softwareByName(entry.name)
        else -> hardware && entry.softwareOnly != true
    }

    private fun usable(entries: List<CodecEntry>): List<CodecEntry> =
        entries.filter { !it.encoder && !it.alias && !it.secure && !isKnownBad(it.name) }

    fun hardwareList(entries: List<CodecEntry>): List<CodecEntry> =
        usable(entries).filter { isHardware(it) }
            .sortedWith(compareByDescending<CodecEntry> { it.sizeSupported }.thenByDescending { it.lowLatency })

    fun hardware(entries: List<CodecEntry>): CodecEntry? =
        hardwareList(entries).firstOrNull()

    fun softwareList(entries: List<CodecEntry>): List<CodecEntry> =
        usable(entries).filter { isSystemSoftware(it.name) && !isHardware(it) }
            .sortedBy { if (it.name.lowercase().startsWith("c2.")) 0 else 1 }

    fun software(entries: List<CodecEntry>): CodecEntry? =
        softwareList(entries).firstOrNull()

    fun chain(entries: List<CodecEntry>): List<String> {
        val chain = (hardwareList(entries) + softwareList(entries)).map { it.name }.distinct()
        if (chain.isNotEmpty()) return chain
        return listOf(usable(entries).firstOrNull()?.name ?: "")
    }

    val VENDOR_KEYS: Map<String, List<VendorKey>> = linkedMapOf(
        "Qualcomm" to listOf(
            VendorKey("vendor.qti-ext-dec-low-latency.enable", 1),
            VendorKey("vendor.qti-ext-dec-picture-order.enable", 1),
        ),
        "MediaTek" to listOf(
            VendorKey("vendor.mtk.vdec.low-latency.mode", 1),
            VendorKey("vendor.mtk.vdec.no-reorder", 1),
        ),
        "Samsung" to listOf(
            VendorKey("vendor.sec.dec.low-latency.enable", 1),
            VendorKey("vendor.sec.dec.output-order.enable", 1),
        ),
        "HiSilicon" to listOf(
            VendorKey("vendor.hisi-ext-dec-low-latency.enable", 1),
            VendorKey("vendor.hisi-ext-low-latency-video-dec.video-scene-for-low-latency-req", 1),
        ),
        "NVIDIA" to listOf(VendorKey("vendor.nvidia.low-latency.enable", 1)),
        "Amlogic" to listOf(VendorKey("vendor.amlogic.lowlatency.mode", 1)),
        "generic" to listOf(
            VendorKey("vendor.low-latency.enable", 1),
            VendorKey("vendor.rtc-ext-dec-low-latency.enable", 1),
        ),
    )

    const val TYPE_INTEGER = 1
    const val TYPE_LONG = 2

    fun vendorKeys(supported: Map<String, Int>): List<Pair<String, VendorKey>> {
        val chosen = ArrayList<Pair<String, VendorKey>>()
        for (key in VENDOR_KEYS.values.flatten()) {
            val name = listOf(key.name, key.name + ".value", key.name + ".enable").firstOrNull { it in supported }
                ?: continue
            val type = supported.getValue(name)
            if (type == TYPE_INTEGER || type == TYPE_LONG) chosen.add(name to key)
        }
        return chosen
    }

    fun formatKeys(
        lowLatencyFeature: Boolean,
        vendor: Map<String, Int>,
        setup: Setup = Setup.Full,
        operatingRate: Boolean = false,
        targetFps: Int = 120,
    ): Map<String, Number> {
        val keys = LinkedHashMap<String, Number>()
        if (setup == Setup.Plain) return keys
        if (lowLatencyFeature) keys["low-latency"] = 1
        keys["priority"] = 0
        if (setup != Setup.Full) return keys
        if (operatingRate) {
            keys["operating-rate"] = Short.MAX_VALUE.toInt()
        } else if (targetFps > 0) {
            keys["operating-rate"] = targetFps.coerceAtLeast(60)
        }
        for ((name, key) in vendorKeys(vendor)) {
            keys[name] = if (vendor[name] == TYPE_LONG) key.value.toLong() else key.value
        }
        return keys
    }

    fun operatingRate(name: String): Boolean {
        val n = name.lowercase()
        return (n.startsWith("c2.qti.") || n.startsWith("omx.qcom.")) && !isKnownBad(n) && !softwareByName(n)
    }

    val REAL_TIME_SIZES = listOf(
        3840 to 2160,
        3200 to 1800,
        2560 to 1440,
        1920 to 1080,
        1280 to 720,
    )

    fun cutover(now: Configured?, codec: Int, width: Int, height: Int): Cutover = when {
        now == null || now.codec != codec -> Cutover.Rebuild
        width <= 0 || height <= 0 || (width == now.width && height == now.height) -> Cutover.Keep
        else -> Cutover.Rebuild
    }
}

class DecoderChain(val names: List<String>, private val strikesToMove: Int = 2, private val windowMs: Long = 30_000) {
    enum class Step { Same, Next, Wrapped }

    var level = 0
        private set
    val current: String? get() = names.getOrNull(level)
    val size: Int get() = names.size
    private val strikes = ArrayList<Long>()

    fun fault(fault: Fault, nowMs: Long): Step {
        if (fault == Fault.Reclaimed) return Step.Same
        if (fault == Fault.StartFailed) {
            return advance()
        }
        strikes.removeAll { nowMs - it > windowMs }
        strikes.add(nowMs)
        if (strikes.size < strikesToMove) return Step.Same
        strikes.clear()
        return advance()
    }

    private fun advance(): Step {
        if (names.isEmpty()) return Step.Wrapped
        if (level + 1 < names.size) {
            level++
            return Step.Next
        }
        level = 0
        return Step.Wrapped
    }
}

object DeviceCodecs {
    private fun entries(mime: String, width: Int, height: Int): List<CodecEntry> {
        val list = MediaCodecList(MediaCodecList.ALL_CODECS).codecInfos
        return list.mapNotNull { info ->
            if (mime !in info.supportedTypes) return@mapNotNull null
            val caps = runCatching { info.getCapabilitiesForType(mime) }.getOrNull() ?: return@mapNotNull null
            val video = caps.videoCapabilities
            val lowLatency = Build.VERSION.SDK_INT >= 30 &&
                caps.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency)
            val secure = caps.isFeatureRequired(MediaCodecInfo.CodecCapabilities.FEATURE_SecurePlayback) ||
                caps.isFeatureRequired(MediaCodecInfo.CodecCapabilities.FEATURE_TunneledPlayback) ||
                info.name.lowercase().contains(".secure")
            val hardware = if (Build.VERSION.SDK_INT >= 29) info.isHardwareAccelerated else null
            val softwareOnly = if (Build.VERSION.SDK_INT >= 29) info.isSoftwareOnly else null
            val alias = if (Build.VERSION.SDK_INT >= 29) info.isAlias else false
            val sizeSupported = video?.isSizeSupported(width, height) ?: true
            CodecEntry(
                name = info.name,
                encoder = info.isEncoder,
                alias = alias,
                secure = secure,
                hardware = hardware,
                softwareOnly = softwareOnly,
                lowLatency = lowLatency,
                sizeSupported = sizeSupported,
            )
        }
    }

    /** Whether a hardware decoder here says it keeps up with this size at this frame rate. */
    fun decodesInTime(mime: String, width: Int, height: Int, fps: Int): Boolean =
        hardwareVideo(mime).any { v ->
            runCatching { v.areSizeAndRateSupported(width, height, fps.toDouble()) }.getOrDefault(false)
        }

    private val hardwareVideoByMime = ConcurrentHashMap<String, List<MediaCodecInfo.VideoCapabilities>>()

    private fun hardwareVideo(mime: String): List<MediaCodecInfo.VideoCapabilities> =
        hardwareVideoByMime.getOrPut(mime) {
            val names = Decoders.hardwareList(entries(mime, 1920, 1080)).map { it.name }
            MediaCodecList(MediaCodecList.ALL_CODECS).codecInfos
                .filter { !it.isEncoder && it.name in names }
                .mapNotNull { runCatching { it.getCapabilitiesForType(mime).videoCapabilities }.getOrNull() }
        }

    fun chain(mime: String, width: Int, height: Int): List<String> =
        Decoders.chain(entries(mime, width, height))

    // CodecProfileLevel.HEVCProfileMain444 (0x10)
    private const val HEVC_PROFILE_MAIN_444 = 0x10
    @Volatile private var hevc444Cache: Boolean? = null

    fun hasHardwareHevc(): Boolean =
        Decoders.hardware(entries(MediaFormat.MIMETYPE_VIDEO_HEVC, 1920, 1080)) != null

    /**
     * Probes whether any hardware HEVC decoder on this device declares and actually decodes
     * HEVC Main 4:4:4 (128x128 sample keyframe). Cached per process.
     */
    fun hasHardwareHevc444(): Boolean {
        hevc444Cache?.let { return it }
        val supported = probeHardwareHevc444()
        hevc444Cache = supported
        return supported
    }

    private fun probeHardwareHevc444(): Boolean {
        val mime = MediaFormat.MIMETYPE_VIDEO_HEVC
        val hwDecoders = Decoders.hardwareList(entries(mime, 1920, 1080))
        if (hwDecoders.isEmpty()) return false
        val allInfos = MediaCodecList(MediaCodecList.ALL_CODECS).codecInfos
        for (entry in hwDecoders) {
            val info = allInfos.firstOrNull { !it.isEncoder && it.name == entry.name } ?: continue
            val profiles = runCatching { info.getCapabilitiesForType(mime).profileLevels }.getOrNull() ?: continue
            if (profiles.none { it.profile == HEVC_PROFILE_MAIN_444 }) continue
            if (tryDecodeHevc444Sample(entry.name, mime)) return true
        }
        return false
    }

    private fun tryDecodeHevc444Sample(codecName: String, mime: String): Boolean {
        val au = HEVC_444_SAMPLE_AU
        var texture: SurfaceTexture? = null
        var surface: Surface? = null
        var codec: MediaCodec? = null
        return try {
            texture = SurfaceTexture(0)
            surface = Surface(texture)
            codec = MediaCodec.createByCodecName(codecName)
            val format = MediaFormat.createVideoFormat(mime, 128, 128)
            codec.configure(format, surface, null, 0)
            codec.start()

            val inIdx = codec.dequeueInputBuffer(50_000)
            if (inIdx < 0) return false
            val inBuf = codec.getInputBuffer(inIdx) ?: return false
            inBuf.clear()
            inBuf.put(au)
            codec.queueInputBuffer(inIdx, 0, au.size, 0, MediaCodec.BUFFER_FLAG_KEY_FRAME)

            val eofIdx = codec.dequeueInputBuffer(50_000)
            if (eofIdx >= 0) {
                codec.queueInputBuffer(eofIdx, 0, 0, 0, MediaCodec.BUFFER_FLAG_END_OF_STREAM)
            }

            val info = MediaCodec.BufferInfo()
            val deadline = System.nanoTime() + 300_000_000L
            while (System.nanoTime() < deadline) {
                val outIdx = codec.dequeueOutputBuffer(info, 20_000)
                if (outIdx >= 0) {
                    val hasSize = info.size > 0
                    codec.releaseOutputBuffer(outIdx, false)
                    if (hasSize) return true
                    if (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0) return false
                } else if (outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    continue
                } else if (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0) {
                    return false
                }
            }
            false
        } catch (_: Exception) {
            false
        } finally {
            runCatching { codec?.stop() }
            runCatching { codec?.release() }
            runCatching { surface?.release() }
            runCatching { texture?.release() }
        }
    }

    // 128x128 HEVC Main 4:4:4 keyframe (VPS + SPS + PPS + IDR slice) matching Apple VideoToolbox probe.
    private val HEVC_444_SAMPLE_AU: ByteArray by lazy {
        val vps = byteArrayOf(0x40, 0x01, 0x0c, 0x01, 0xff.toByte(), 0xff.toByte(), 0x04, 0x08, 0x00, 0x00, 0x03, 0x00, 0x9e.toByte(), 0x28, 0x00, 0x00, 0x03, 0x00, 0x00, 0x1e, 0xba.toByte(), 0x02, 0x40)
        val sps = byteArrayOf(0x42, 0x01, 0x01, 0x04, 0x08, 0x00, 0x00, 0x03, 0x00, 0x9e.toByte(), 0x28, 0x00, 0x00, 0x03, 0x00, 0x00, 0x1e, 0x90.toByte(), 0x02, 0x04, 0x04, 0x0b, 0x2d, 0xd4.toByte(), 0x92.toByte(), 0x65, 0x78, 0x0b, 0x40, 0x40, 0x00, 0x00, 0x03, 0x00, 0x40, 0x00, 0x00, 0x03, 0x00, 0x42)
        val pps = byteArrayOf(0x44, 0x01, 0xc1.toByte(), 0x72, 0x86.toByte(), 0x0c, 0x02, 0x24)
        val slice = byteArrayOf(0x28, 0x01, 0xaf.toByte(), 0x78, 0xeb.toByte(), 0xae.toByte(), 0xfb.toByte(), 0xfe.toByte(), 0x75, 0x57, 0xca.toByte(), 0xc1.toByte(), 0x71, 0x43, 0x16, 0xf5.toByte(), 0xc2.toByte(), 0x40, 0x91.toByte(), 0x80.toByte())
        val sc = byteArrayOf(0x00, 0x00, 0x00, 0x01)
        sc + vps + sc + sps + sc + pps + sc + slice
    }

    fun inspect(): DeviceCodecSummary {
        val h264Entries = entries(MediaFormat.MIMETYPE_VIDEO_AVC, 1920, 1080)
        val hevcEntries = entries(MediaFormat.MIMETYPE_VIDEO_HEVC, 1920, 1080)
        val h264Hw = Decoders.hardware(h264Entries)
        val hevcHw = Decoders.hardware(hevcEntries)

        fun maxSupport(mime: String, codecName: String?): String {
            if (codecName == null) return "仅软件解码"
            val info = MediaCodecList(MediaCodecList.ALL_CODECS).codecInfos
                .firstOrNull { !it.isEncoder && it.name == codecName } ?: return "未知"
            val vc = runCatching { info.getCapabilitiesForType(mime).videoCapabilities }.getOrNull()
                ?: return "未知"
            for ((w, h) in Decoders.REAL_TIME_SIZES) {
                for (fps in listOf(120.0, 60.0)) {
                    if (vc.areSizeAndRateSupported(w, h, fps)) {
                        return "${w}×$h @ ${fps.toInt()} fps"
                    }
                }
            }
            return "1080p 以下"
        }

        return DeviceCodecSummary(
            h264Decoder = h264Hw?.name ?: Decoders.software(h264Entries)?.name,
            h264LowLatency = h264Hw?.lowLatency == true,
            h264MaxRealTime = maxSupport(MediaFormat.MIMETYPE_VIDEO_AVC, h264Hw?.name),
            hevcDecoder = hevcHw?.name ?: Decoders.software(hevcEntries)?.name,
            hevcLowLatency = hevcHw?.lowLatency == true,
            hevcMaxRealTime = maxSupport(MediaFormat.MIMETYPE_VIDEO_HEVC, hevcHw?.name),
            hevcAvailable = hevcHw != null,
            hevc444Available = hasHardwareHevc444(),
        )
    }
}
