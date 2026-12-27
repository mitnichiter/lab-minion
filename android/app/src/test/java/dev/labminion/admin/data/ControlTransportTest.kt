package dev.labminion.admin.data

import dev.labminion.admin.core.CommandReceipt
import java.io.IOException
import kotlinx.coroutines.*
import kotlinx.coroutines.test.*
import org.junit.Assert.*
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class ControlTransportTest {
    private val device = "11111111-1111-4111-8111-111111111111"
    private fun action(lock: Boolean = true) = ControlCommand.create(device, lock, 30, "Maintenance")
    private fun receipt(command: ControlCommand, status: String, error: String? = null) =
        CommandReceipt(command.commandId, status, "2026-12-27T00:01:00Z", error)
    private suspend fun unavailable(): CommandReceipt = throw IOException("offline")

    @Test fun lockValidationUsesUnicodeScalarsAndPreservesExactPayload() {
        for (message in listOf("😀".repeat(256), "a".repeat(488) + "😀".repeat(12), "  Maintenance €  ")) {
            val command = ControlCommand.create(device, true, 30, message)
            assertEquals(message, command.message)
            assertEquals(command.lanPayload()["message"], command.cloudPayload()["message"])
        }
        for (message in listOf("", " \u00A0\u2007\u202F", "Pause\u0085", "\uD800", "\uDC00",
            "a".repeat(501), "😀".repeat(257))) {
            assertThrows(IllegalArgumentException::class.java) { ControlCommand.create(device, true, 30, message) }
        }
    }

    @Test fun backgroundCloudPersistenceTimesOutAfterLanSuccessWithoutUnboundedRetries() = runTest {
        val command = action()
        var attempts = 0
        var stopped = 0
        val transport = ControlTransport(backgroundScope,
            sendLan = { delay(50); receipt(it, "applied") },
            sendCloud = { attempts++; try { awaitCancellation() } finally { stopped++ } },
            readLan = { _, _ -> unavailable() }, readCloud = { unavailable() })
        assertEquals("applied", transport.dispatch(command).status)
        assertEquals(50L, currentTime)
        advanceTimeBy(8_100); runCurrent()
        assertEquals(2, attempts)
        assertEquals(2, stopped)
        assertEquals(8_150L, currentTime)
        assertEquals("applied", transport.status(command.commandId).status)
    }

    @Test fun lanAppliedReturnsPromptlyWhileSameIdentityCloudRetrySurvivesCallerReturn() = runTest {
        val command = action()
        val cloudIds = mutableListOf<String>()
        val cloudFinished = CompletableDeferred<Unit>()
        val transport = ControlTransport(backgroundScope,
            sendLan = { delay(50); receipt(it, "applied") },
            sendCloud = {
                cloudIds.add(it.commandId)
                if (cloudIds.size == 1) { delay(500); throw IOException("response lost after persistence") }
                delay(1_000)
                cloudFinished.complete(Unit)
                receipt(it, "queued")
            },
            readLan = { _, _ -> unavailable() }, readCloud = { unavailable() })
        val result = transport.dispatch(command)
        assertEquals("applied", result.status)
        assertEquals(50L, currentTime)
        assertFalse(cloudFinished.isCompleted)
        advanceTimeBy(2_000); runCurrent()
        assertTrue(cloudFinished.isCompleted)
        assertEquals(listOf(command.commandId, command.commandId), cloudIds)
        assertEquals("applied", transport.status(command.commandId).status)
    }

    @Test fun fastCloudQueueCannotHideSlightlyLaterLanApplication() = runTest {
        val command = action()
        val transport = ControlTransport(backgroundScope,
            sendLan = { delay(150); receipt(it, "applied") },
            sendCloud = { receipt(it, "queued") },
            readLan = { _, _ -> unavailable() }, readCloud = { unavailable() })
        assertEquals("applied", transport.dispatch(command).status)
        assertEquals(150L, currentTime)
    }

    @Test fun cloudOnlyIsQueuedNotAppliedAndLaterActualFailureIsVisible() = runTest {
        val command = action()
        val transport = ControlTransport(backgroundScope,
            sendLan = { unavailable() }, sendCloud = { receipt(it, "queued") },
            readLan = { _, _ -> unavailable() }, readCloud = { receipt(command, "failed", "No interactive session") })
        assertEquals("queued", transport.dispatch(command).status)
        val actual = transport.status(command.commandId)
        assertEquals("failed", actual.status)
        assertEquals("No interactive session", actual.error)
    }

    @Test fun queuedLanReceiptCanBecomeAppliedWhileCloudStatusIsStalled() = runTest {
        val command = action(false)
        val transport = ControlTransport(backgroundScope,
            sendLan = { receipt(it, "queued") }, sendCloud = { unavailable() },
            readLan = { receivedDevice, id -> assertEquals(device, receivedDevice); assertEquals(command.commandId, id); delay(20); receipt(command, "applied") },
            readCloud = { delay(10_000); unavailable() })
        assertEquals("queued", transport.dispatch(command).status)
        val before = currentTime
        assertEquals("applied", transport.status(command.commandId).status)
        assertEquals(20L, currentTime - before)
    }

    @Test fun cloudQueueExpiryNeverOverridesActualLanExecution() {
        val command = action()
        assertEquals("applied", mergeControlReceipts(receipt(command, "applied"), receipt(command, "expired"))!!.status)
        assertEquals("failed", mergeControlReceipts(receipt(command, "failed", "No session"), receipt(command, "queued"))!!.status)
        assertEquals("queued", mergeControlReceipts(null, receipt(command, "queued"))!!.status)
    }

    @Test fun unacknowledgedPathsAreUnknownNotInventedFailedOrApplied() = runTest {
        val command = action()
        var attempts = 0
        val transport = ControlTransport(backgroundScope,
            sendLan = { awaitCancellation() }, sendCloud = { attempts++; awaitCancellation() },
            readLan = { _, _ -> unavailable() }, readCloud = { unavailable() }, lanTimeoutMillis = 100, cloudTimeoutMillis = 100)
        try { transport.dispatch(command); fail("No receipt exists") }
        catch (error: IOException) { assertTrue(error.message!!.contains("unknown")); assertTrue(error.message!!.contains(command.commandId)) }
        assertEquals(2, attempts)
        assertEquals(350L, currentTime)
    }

    @Test fun cancellationCancelsBothInFlightRequests() = runTest {
        var cancelledLan = false
        var cancelledCloud = false
        val transport = ControlTransport(backgroundScope,
            sendLan = { try { awaitCancellation() } finally { cancelledLan = true } },
            sendCloud = { try { awaitCancellation() } finally { cancelledCloud = true } },
            readLan = { _, _ -> unavailable() }, readCloud = { unavailable() })
        val pending = launch { transport.dispatch(action()) }
        runCurrent()
        pending.cancelAndJoin(); runCurrent()
        assertTrue(cancelledLan)
        assertTrue(cancelledCloud)
    }

    @Test fun malformedReceiptOnOnePathCannotDefeatValidOtherPath() = runTest {
        val command = action()
        val transport = ControlTransport(backgroundScope,
            sendLan = { receipt(action(), "applied") }, sendCloud = { receipt(it, "queued") },
            readLan = { _, _ -> unavailable() }, readCloud = { receipt(command, "applied") })
        assertEquals("queued", transport.dispatch(command).status)
        assertEquals("applied", transport.status(command.commandId).status)
    }

    @Test fun identityConflictIsNotRetriedAsAnotherCloudCommand() = runTest {
        val command = action()
        var attempts = 0
        val transport = ControlTransport(backgroundScope,
            sendLan = { receipt(it, "applied") }, sendCloud = { attempts++; throw AdminApiException(409) },
            readLan = { _, _ -> unavailable() }, readCloud = { unavailable() })
        assertEquals("applied", transport.dispatch(command).status)
        runCurrent()
        assertEquals(1, attempts)
    }

    @Test fun admissionIsBoundedAndCancellationReleasesSlotsForANewAction() = runTest {
        var canApply = false
        val transport = ControlTransport(backgroundScope,
            sendLan = { if (canApply) receipt(it, "applied") else awaitCancellation() },
            sendCloud = { if (canApply) receipt(it, "queued") else awaitCancellation() },
            readLan = { _, _ -> unavailable() }, readCloud = { unavailable() })
        val pending = List(4) { launch { transport.dispatch(action()) } }
        runCurrent()
        try { transport.dispatch(action()); fail("A fifth concurrent delivery must be rejected") }
        catch (error: IOException) { assertTrue(error.message!!.contains("still being delivered")) }
        pending.forEach { it.cancel() }
        pending.forEach { it.join() }
        runCurrent()
        canApply = true
        assertEquals("applied", transport.dispatch(action()).status)
    }
}
