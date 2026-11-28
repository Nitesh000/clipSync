package dev.clipsync.core

import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.filterIsInstance
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/**
 * Regression: stopping discovery after a service was found crashed the app (NsdManager delivered
 * its "callback unregistered" to an executor we had already shut down). It happened every time
 * the phone connected in the background, so the app crash-looped and dropped Mac clipboards.
 * A crash here kills the instrumentation process, so the test fails with "Process crashed".
 */
@RunWith(AndroidJUnit4::class)
class DiscoveryStopTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext
    private val nsd = context.getSystemService(NsdManager::class.java)
    private val name = "clipsync-test-" + UUID.randomUUID().toString().take(8)
    private var registration: NsdManager.RegistrationListener? = null

    @Before
    fun advertiseFakeMac() {
        val registered = CountDownLatch(1)
        val listener = object : NsdManager.RegistrationListener {
            override fun onServiceRegistered(info: NsdServiceInfo) = registered.countDown()
            override fun onRegistrationFailed(info: NsdServiceInfo, errorCode: Int) = error("register failed: $errorCode")
            override fun onServiceUnregistered(info: NsdServiceInfo) {}
            override fun onUnregistrationFailed(info: NsdServiceInfo, errorCode: Int) {}
        }
        val info = NsdServiceInfo().apply {
            serviceName = name
            serviceType = Discovery.SERVICE_TYPE
            port = 58999
            setAttribute("id", "test-mac")
            setAttribute("v", "1")
        }
        nsd.registerService(info, NsdManager.PROTOCOL_DNS_SD, listener)
        registration = listener
        check(registered.await(10, TimeUnit.SECONDS)) { "fake service didn't register" }
    }

    @After
    fun stopAdvertising() {
        registration?.let { runCatching { nsd.unregisterService(it) } }
    }

    @Test
    fun stoppingDiscoveryAfterFindingAServiceDoesNotCrash() = runBlocking {
        repeat(3) { round ->
            val found = withTimeout(20_000) {
                Discovery(context).browse()
                    .filterIsInstance<DiscoveryEvent.Found>()
                    .first { it.info.serviceName == name } // first{} cancels the flow, so discovery stops
            }
            assertEquals("round $round", 58999, found.info.port)
            delay(1_500) // NsdManager's late callbacks arrive here; before the fix the app crashed
        }
    }
}
