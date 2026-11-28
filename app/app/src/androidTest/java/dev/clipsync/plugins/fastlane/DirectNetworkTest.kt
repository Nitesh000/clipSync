package dev.clipsync.plugins.fastlane

import android.Manifest
import android.util.Log
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

/** Opens and closes the fast-transfer network on a real Android stack (emulator or phone). */
@RunWith(AndroidJUnit4::class)
class DirectNetworkTest {
    @Test
    fun opensWifiDirectGroup() = runBlocking {
        val inst = InstrumentationRegistry.getInstrumentation()
        val context = inst.targetContext
        inst.uiAutomation.grantRuntimePermission(context.packageName, Manifest.permission.NEARBY_WIFI_DEVICES)
        val net = DirectNetworks.open(context) {}
        try {
            Log.i("DirectNetworkTest", "kind=${net.kind} band=${net.band} ssid=${net.ssid} passLen=${net.passphrase.length}")
            assertTrue(net.ssid.isNotBlank())
            assertTrue(net.passphrase.length >= 8)
        } finally {
            net.close()
        }
        // A second session right after must work too (no leftover group / BUSY).
        DirectNetworks.open(context) {}.close()
    }
}
