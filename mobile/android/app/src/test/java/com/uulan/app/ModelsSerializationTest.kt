package com.uulan.app

import com.uulan.app.model.AddressParser
import com.uulan.app.model.AppConfig
import com.uulan.app.model.Appearance
import com.uulan.app.model.CodecPref
import com.uulan.app.model.ConnectionPreset
import com.uulan.app.model.DiscoveredHost
import com.uulan.app.model.Quality
import com.uulan.app.model.RemoteCombo
import com.uulan.app.model.RemoteFileEntry
import com.uulan.app.model.Resolution
import com.uulan.app.model.SavedHost
import com.uulan.app.model.MobileControlPrefs
import com.uulan.app.model.SecondScreenLabels
import com.uulan.app.model.SecondScreenState
import com.uulan.app.model.SecondScreenWords
import com.uulan.app.model.SessionInfo
import com.uulan.app.model.StreamSettings
import com.uulan.app.model.TransferItem
import com.uulan.app.model.UiConfig
import com.uulan.app.ui.noSecondScreen
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ModelsSerializationTest {
    @Test
    fun streamSettingsBitrateAndHevcAutoRules() {
        val settings = StreamSettings(
            maxResolution = Resolution.R2160,
            fps = 60,
            quality = Quality.Ultra,
            codec = CodecPref.Auto,
            chroma444 = false,
        )
        assertTrue(settings.useHevc(3840, 2160, hevcAvailable = true))
        assertFalse(settings.useHevc(3840, 2160, hevcAvailable = false))
        assertEquals(74649, settings.bitrateKbps(3840, 2160))

        val custom = settings.copy(quality = Quality.Custom, customMbps = 500)
        assertEquals(400_000, custom.bitrateKbps(3840, 2160))

        val s444 = StreamSettings(maxResolution = Resolution.R1080, codec = CodecPref.Auto, chroma444 = true)
        assertTrue(s444.useHevc(1920, 1080, hevcAvailable = true))
    }

    @Test
    fun hostScreenIsSentAsItIs() {
        // 以前存的「分辨率」（默认 2K）不再沿用；画质只改码率，不改请求的尺寸。
        val old = StreamSettings.fromJson(JSONObject("""{"resolution":"R1440","quality":"Smooth"}"""))
        assertEquals(Resolution.Native, old.maxResolution)
        val p = JSONObject(old.toConnectParamsJson("192.168.1.20", 47800, "pw", 0, 3840, 2160, true))
        assertEquals(0, p.getInt("width"))
        assertEquals(39813, p.getInt("kbps"))
        // 「自动」在小画面上也优先 HEVC，由被控端定；选了 H.264、或本机解不了就不提。
        fun asked(codec: CodecPref, hevc: Boolean) =
            JSONObject(old.copy(codec = codec).toConnectParamsJson("h", 1, "pw", 0, 1920, 1080, hevc)).let {
                it.getBoolean("hevc") to it.getBoolean("prefer_hevc")
            }
        assertEquals(false to true, asked(CodecPref.Auto, true))
        assertEquals(false to false, asked(CodecPref.Auto, false))
        assertEquals(false to false, asked(CodecPref.H264, true))
        // 不知道对方屏幕多大：可能是 4K，用 HEVC；限制到 2K 时不用。
        assertTrue(StreamSettings().useHevc(0, 0, hevcAvailable = true))
        assertFalse(StreamSettings(maxResolution = Resolution.R1440).useHevc(0, 0, hevcAvailable = true))
        assertEquals("超清（约 149 Mbit/s）", StreamSettings().qualityLabel(Quality.Ultra, 3840, 2160))
        assertEquals("超清", StreamSettings().qualityLabel(Quality.Ultra))
    }

    @Test
    fun configAndConnectParamsRoundTrip() {
        val cfg = AppConfig(
            settings = StreamSettings(
                maxResolution = Resolution.R1080,
                fps = 90,
                quality = Quality.Original,
                customMbps = 120,
                codec = CodecPref.Hevc,
                chroma444 = true,
                audio = false,
                clipboard = true,
                cursorInVideo = true,
                swapCtrlCmd = false,
                showStats = false,
                edgePos = 0.25f,
            ),
            hosts = listOf(
                SavedHost(addr = "192.168.1.20", port = 47800, name = "Studio-Mac", password = "secret", displayId = 2, os = 0),
            ),
            ui = UiConfig(appearance = Appearance.Dark),
        )
        val parsed = AppConfig.fromJsonString(cfg.toJsonString())
        assertEquals(Resolution.R1080, parsed.settings.maxResolution)
        assertEquals(90, parsed.settings.fps)
        assertEquals(Quality.Original, parsed.settings.quality)
        assertEquals(CodecPref.Hevc, parsed.settings.codec)
        assertTrue(parsed.settings.chroma444)
        assertFalse(parsed.settings.audio)
        assertEquals(Appearance.Dark, parsed.ui.appearance)
        assertEquals(1, parsed.hosts.size)
        assertEquals("Studio-Mac", parsed.hosts[0].name)

        val connectJson = JSONObject(
            parsed.settings.toConnectParamsJson("192.168.1.20", 47800, "secret", 2, 2560, 1440, true, 1920, 1080),
        )
        assertEquals("192.168.1.20", connectJson.getString("host"))
        assertEquals(47800, connectJson.getInt("port"))
        assertEquals(1920, connectJson.getInt("width"))
        assertEquals(1080, connectJson.getInt("height"))
        assertEquals(90, connectJson.getInt("fps"))
        assertTrue(connectJson.getBoolean("hevc"))
        assertTrue(connectJson.getBoolean("chroma_444"))
    }

    @Test
    fun secondScreenChoicesAreKept() {
        val cfg = AppConfig(settings = StreamSettings(secondScreenText = "large", secondScreenInput = true))
        val parsed = AppConfig.fromJsonString(cfg.toJsonString()).settings
        assertEquals("large", parsed.secondScreenText)
        assertTrue(parsed.secondScreenInput)
        // A config from before there were second screens.
        val old = AppConfig.fromJsonString("""{"settings":{"fps":60}}""").settings
        assertEquals("normal", old.secondScreenText)
        assertFalse(old.secondScreenInput)

        val pc = "192.168.1.20:47800"
        val asScreen = MobileControlPrefs().used(pc, SecondScreenState(portrait = true))
        assertTrue(pc in asScreen.screenOf)
        assertTrue(asScreen.screenPortrait)
        val controlled = asScreen.used(pc, null)
        assertFalse(pc in controlled.screenOf)
        assertTrue(controlled.screenPortrait)

        val found = DiscoveredHost.listFromJson(
            """[{"addr":"192.168.1.8","port":47800,"version":2,"name":"a","os":1,"displays":[],"second_screen":"no"},
                {"addr":"192.168.1.9","port":47800,"version":2,"name":"b","os":0,"displays":[]}]""",
        )
        assertNotNull(noSecondScreen(found[0].secondScreen))
        assertNull(noSecondScreen(found[1].secondScreen))
    }

    @Test
    fun secondScreenWordsAndNames() {
        val words = SecondScreenWords.fromJson(
            """{"enter":"e","hands_off":"h","input_on":"i"}""",
        )
        assertEquals("e", words?.enter)
        assertEquals("h", words?.handsOff)
        assertNull(SecondScreenWords.fromJson(""))

        val labels = SecondScreenLabels.fromJson(
            """{"control":"c","screen":"s","sides":[{"code":2,"label":"left"}],"text_sizes":[{"id":"normal","label":"n"}]}""",
        )
        assertEquals("c", labels.control)
        assertEquals("s", labels.screen)
        assertEquals(listOf(2 to "left"), labels.sides)
        assertEquals(listOf("normal" to "n"), labels.textSizes)
    }

    @Test
    fun addressParserHandlesIpv4PortAndIpv6() {
        val p1 = AddressParser.parseHostPort("192.168.1.10")
        assertEquals("192.168.1.10", p1?.host)
        assertEquals(SavedHost.DEFAULT_PORT, p1?.port)

        val p2 = AddressParser.parseHostPort("192.168.1.10:47900")
        assertEquals("192.168.1.10", p2?.host)
        assertEquals(47900, p2?.port)

        val p3 = AddressParser.parseHostPort("[fe80::1]:47805")
        assertEquals("fe80::1", p3?.host)
        assertEquals(47805, p3?.port)

        assertNull(AddressParser.parseHostPort("192.168.1.10:99999"))
        assertNull(AddressParser.parseHostPort("   "))
    }

    @Test
    fun discoverySessionAndTransferJsonParsing() {
        val disc = DiscoveredHost.listFromJson(
            """[{"addr":"192.168.1.8","port":47800,"version":2,"name":"WorkPC","os":1,"displays":[{"id":1,"width":2560,"height":1440,"main":true,"name":"DELL"}]}]""",
        )
        assertEquals(1, disc.size)
        assertEquals("Windows", disc[0].osLabel)
        assertEquals(2560 to 1440, disc[0].primaryDisplaySize)

        val info = SessionInfo.fromJson(
            """{"token":123,"udp_port":47801,"width":2560,"height":1440,"fps":120,"kbps":80000,"hevc":true,"chroma_444":true,"audio":true,"clipboard":true,"file_clip":true,"file_clip_bidir":true,"file_browse":true,"telemetry":true,"display_id":1,"displays":[],"host_name":"MacMini","host_os":0,"peer_ip":"192.168.1.9"}""",
        )
        assertNotNull(info)
        assertEquals("HEVC 4:4:4", info?.codecLabel)
        assertTrue(info?.fileBrowse == true)

        val dir = RemoteFileEntry.parseListing(
            """{"dir":"/Users/test","parent":"/Users","entries":[{"name":"Docs","path":"/Users/test/Docs","kind":"folder","size":0,"modified_ms":100}]}""",
        )
        assertNull(dir.error)
        assertEquals(1, dir.entries.size)
        assertTrue(dir.entries[0].isNavigable)

        val transfers = TransferItem.listFromJson(
            """[{"dir":"recv","title":"photos.zip","detail":"50%","fraction":0.5,"cancelling":false}]""",
        )
        assertEquals(1, transfers.size)
        assertEquals(0.5f, transfers[0].fraction ?: 0f, 0.001f)

        assertEquals(10, RemoteCombo.fallbackForHostOs(1).size)
        assertEquals(9, RemoteCombo.fallbackForHostOs(0).size)
    }

    @Test
    fun connectionPresetsMatchSettingsAndCursorOverridePreservesSetting() {
        val crisp = StreamSettings(
            fps = 90,
            quality = Quality.Original,
            codec = CodecPref.Auto,
            chroma444 = true,
        )
        assertEquals("crisp_444", ConnectionPreset.matching(crisp, hevc444Available = true)?.id)
        assertNull(ConnectionPreset.matching(crisp, hevc444Available = false))

        val base = StreamSettings(cursorInVideo = false)
        val json = JSONObject(
            base.toConnectParamsJson("192.168.1.20", 47800, "pw", 0, 1920, 1080, true, cursorInVideoOverride = true),
        )
        assertTrue(json.getBoolean("cursor_in_video"))
        assertFalse(base.cursorInVideo)
    }
}
