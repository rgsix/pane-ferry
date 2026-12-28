package io.lanremoteapp.android

import android.media.MediaCodec
import org.junit.Assert.*
import org.junit.Test

class VideoTest {
    private val size = Dimensions(301, 201)
    private val target = VideoTarget(1, 4, size)
    private val stream = Stream(target, 3)

    @Test fun oddPaddingNeverChangesTheVisibleTouchRectangle() {
        val view = Viewport(size, Dimensions(700, 402))
        assertEquals(49, view.left)
        assertEquals(0, view.top)
        assertEquals(602, view.width)
        assertEquals(604, view.paddedWidth)
        assertEquals(404, view.paddedHeight)
        assertNull(view.sourceAt(48.99f, 1f))
        assertNull(view.sourceAt(651f, 1f))
        assertNull(view.sourceAt(400f, 402f))
        assertEquals(Pixel(0f, 0f), view.sourceAt(49f, 0f))
        assertEquals(Pixel(300f, 200f), view.sourceAt(650.9f, 401.9f))
        assertEquals(Pixel(300f, 0f), view.sourceAt(1000f, -1f, clamp = true))
    }

    @Test fun portraitLetterboxAndAccurateCursorRoundTrip() {
        val view = Viewport(Dimensions(1920, 1080), Dimensions(960, 1600))
        assertEquals(530, view.top)
        assertEquals(540, view.height)
        assertNull(view.sourceAt(480f, 529f))
        val screen = view.screenAt(Pixel(959f, 539f))
        assertEquals(Pixel(959f, 539f), view.sourceAt(screen.x, screen.y))
        val huge = Dimensions(7200, 5120).constrained()
        assertTrue(huge.width <= 4096 && huge.height <= 4096 && huge.width * huge.height <= 8_000_000)
    }

    @Test fun relativeMovementPreservesSubpixelMotionAndClampsAtEdges() {
        val point = size.move(Pixel(12f, 18f), 5f, -3f, 1.5f)
        assertEquals(Pixel(19.5f, 13.5f), point)
        assertEquals(Pixel(0f, 200f), size.move(point, -300f, 500f, 2f))
    }

    @Test fun fullQueueInvalidatesBacklogAndRequiresIndependentFrame() {
        val queue = FrameQueue(2)
        val gate = FrameGate(target)
        assertFalse(gate.accept(stream, false))
        assertTrue(gate.accept(stream, true))
        repeat(5) { assertTrue(queue.offer("", byteArrayOf())) }
        repeat(2) {
            val stale = queue.poll(0) as FrameQueue.Frame
            assertNotEquals(queue.generation, stale.generation)
        }
        assertSame(FrameQueue.Loss, queue.poll(0))
        assertNull(queue.poll(0))
        gate.lost()
        assertTrue(gate.needsKeyframe)
        assertFalse(gate.accept(stream, false))
        assertTrue(gate.accept(stream, true))
        assertTrue(gate.accept(stream, false))
    }

    @Test fun burstRendersOnlyNewestPictureAndAcknowledgesAllDecodedFrames() {
        val outputs = CodecOutputs()
        val released = mutableListOf<Pair<Int, Boolean>>()
        val acks = mutableListOf<Long>()
        for (id in 1L..3L) outputs.submitted(id * 100, id, 0)
        outputs.dequeued(4, 100, 1, 0)
        outputs.dequeued(6, 200, 1, 0)
        outputs.dequeued(2, 300, 1, 0)
        outputs.dequeued(1, 999, 1, 0) // unknown PTS
        assertTrue(outputs.releaseBatch({ true }, { index, render -> released.add(index to render) }, acks::add))
        assertEquals(listOf(4 to false, 6 to false, 2 to true, 1 to false), released)
        assertEquals(listOf(1L, 2L, 3L), acks)
        assertEquals(0, outputs.pendingCount)
        assertFalse(outputs.releaseBatch({ true }, { _, _ -> fail("released twice") }, { fail("ACK twice") }))
    }

    @Test fun configPreservesThePictureAndEmptyOutputRetiresOnlyItsInput() {
        val outputs = CodecOutputs()
        outputs.submitted(100, 1, 0)
        outputs.submitted(200, 2, 0)
        outputs.dequeued(5, 100, 1, MediaCodec.BUFFER_FLAG_CODEC_CONFIG)
        outputs.dequeued(6, 100, 1, 0)
        outputs.dequeued(7, 200, 0, 0)
        val acks = mutableListOf<Long>()
        assertTrue(outputs.releaseBatch({ true }, { index, render -> assertEquals(index == 6, render) }, acks::add))
        assertEquals(listOf(1L), acks)
        assertEquals(0, outputs.pendingCount)
    }

    @Test fun latestPictureWithoutFeedbackStillRenders() {
        val outputs = CodecOutputs()
        outputs.submitted(100, 42, 0)
        outputs.submitted(200, null, 0)
        outputs.dequeued(1, 100, 1, 0)
        outputs.dequeued(2, 200, 1, 0)
        val acks = mutableListOf<Long>()
        assertTrue(outputs.releaseBatch({ true }, { index, render -> assertEquals(index == 2, render) }, acks::add))
        assertEquals(listOf(42L), acks)
    }

    @Test fun staleSurfaceOrGenerationReleasesBuffersWithoutFeedback() {
        val outputs = CodecOutputs()
        for (initiallyValid in listOf(false, true)) {
            outputs.submitted(100, 1, 0)
            outputs.dequeued(4, 100, 1, 0)
            var valid = initiallyValid
            assertFalse(outputs.releaseBatch({ valid }, { index, render ->
                assertEquals(4, index)
                assertEquals(initiallyValid, render)
                valid = false
            }, { fail("stale feedback") }))
        }
    }

    @Test fun flushAndSameStreamKeyframeRenewFeedbackGeneration() {
        val outputs = CodecOutputs()
        outputs.submitted(100, 1, 0)
        val old = outputs.generation!!
        outputs.reset()
        assertNull(outputs.generation)
        outputs.submitted(200, 2, 1)
        assertNotSame(old, outputs.generation)
        assertEquals(1L, outputs.generation!!.queueEpoch)
        outputs.dequeued(3, 100, 1, 0)
        outputs.dequeued(4, 200, 1, 0)
        val acks = mutableListOf<Long>()
        assertTrue(outputs.releaseBatch({ true }, { index, render -> assertEquals(index == 4, render) }, acks::add))
        assertEquals(listOf(2L), acks)
    }

    @Test fun streamSwitchAndReconnectRejectOldFrames() {
        val gate = FrameGate(target)
        assertTrue(gate.accept(stream, true))
        assertFalse(gate.accept(Stream(target.copy(windowId = 2), 3), true))
        assertFalse(gate.accept(Stream(target.copy(revision = 3), 3), true))
        assertFalse(gate.accept(Stream(target, 4), false))
        assertTrue(gate.accept(Stream(target, 4), true))
        assertFalse(gate.accept(stream, true))
        val afterReconnect = FrameGate(target)
        assertFalse(afterReconnect.accept(Stream(target, 4), false))
        assertTrue(afterReconnect.accept(stream, true))
    }

    @Test fun unsignedStreamIdsAndRepeatedCodecsDoNotAlias() {
        assertEquals(Long.MIN_VALUE, streamBits("9223372036854775808"))
        assertEquals(-1L, streamBits("18446744073709551615"))
        assertNotEquals(streamBits("18446744073709551614"), streamBits("18446744073709551615"))
        assertNotEquals(CodecGeneration(4), CodecGeneration(4))
    }

    @Test fun normalizeThreeAndFourByteAnnexBStartCodes() {
        val data = parameterSets(byteArrayOf(0, 0, 1, 0x67, 0x12, 0, 0, 0, 1, 0x68, 0x56, 0, 0, 1, 0x65, 1))
        assertArrayEquals(byteArrayOf(0, 0, 0, 1, 0x67, 0x12), data.getValue("csd-0").array())
        assertArrayEquals(byteArrayOf(0, 0, 0, 1, 0x68, 0x56), data.getValue("csd-1").array())
    }

    @Test fun hidingOrChangingGeometryDisablesInputUntilNewPicture() {
        val main = RemoteWindow(target, "editor", true, "toplevel")
        val dialog = RemoteWindow(target.copy(windowId = 2), "save", true, "dialog")
        val live = RemoteState(connected = true, selected = 1, windows = listOf(main, dialog), picture = target)
        assertTrue(live.canInput)
        assertFalse(live.canCopy)
        assertFalse(live.copy(authorization = authorization("pending")).canInput)
        assertFalse(live.withWindows(listOf(main.copy(video = target.copy(revision = 5)))).canInput)
        val other = live.withWindows(listOf(main.copy(visible = false), dialog))
        assertEquals(2L, other.selected)
        assertFalse(other.canInput)
    }

    @Test fun lateClipboardReplyCannotWriteAfterSwitchOrReconnectEvenWhenIdsRepeat() {
        val main = RemoteWindow(target, "editor", true, "toplevel")
        val source = RemoteState(epoch = 1, connected = true, windows = listOf(main), selected = 1,
            picture = target, remoteOnly = false, presentation = 3)
        assertTrue(source.sameClipboardOwner(source))
        assertFalse(source.copy(remoteOnly = true).sameClipboardOwner(source))
        assertFalse(source.copy(connected = false).sameClipboardOwner(source))
        assertFalse(source.copy(presentation = 4).sameClipboardOwner(source))
        assertFalse(source.copy(epoch = 2).sameClipboardOwner(source))
        assertFalse(source.copy(authorization = authorization("paused")).sameClipboardOwner(source))
    }
}
