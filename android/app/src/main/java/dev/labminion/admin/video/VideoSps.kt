package dev.labminion.admin.video

import okio.ByteString

/** Parses only bounded SPS syntax, including cropping, before Android's native codec sees it. */
internal object VideoSps {
    fun dimensions(bytes: ByteString, start: Int, end: Int): Pair<Int, Int> {
        val bits = RbspBits(bytes, start, end)
        val profile = bits.read(8)
        bits.read(8); bits.read(8)
        require(bits.ue() <= 31) { "Invalid H.264 SPS identity." }
        var chroma = 1
        if (profile in setOf(100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135)) {
            chroma = bits.ue()
            require(chroma in 0..3) { "Invalid H.264 chroma format." }
            if (chroma == 3) require(bits.read(1) == 0) { "Separate-colour-plane video is not supported." }
            require(bits.ue() == 0 && bits.ue() == 0) { "Only 8-bit screen video is supported." }
            bits.read(1)
            if (bits.read(1) == 1) repeat(if (chroma != 3) 8 else 12) { index ->
                if (bits.read(1) == 1) {
                    var last = 8; var next = 8
                    repeat(if (index < 6) 16 else 64) {
                        if (next != 0) next = (last + bits.se() + 256) and 255
                        if (next != 0) last = next
                    }
                }
            }
        } else require(profile in setOf(66, 77, 88)) { "Unsupported H.264 profile." }
        require(chroma == 1) { "Only 4:2:0 H.264 screen video is supported." }
        require(bits.ue() <= 12) { "Invalid H.264 frame number size." }
        when (bits.ue()) {
            0 -> require(bits.ue() <= 12)
            1 -> { bits.read(1); bits.se(); bits.se(); val cycle = bits.ue(); require(cycle <= 255); repeat(cycle) { bits.se() } }
            2 -> Unit
            else -> error("Invalid H.264 picture order count.")
        }
        require(bits.ue() <= 16) { "Too many H.264 reference pictures." }
        bits.read(1)
        val columns = bits.ue() + 1
        val rows = bits.ue() + 1
        require(columns in 1..120 && rows in 1..68) { "Encoded H.264 dimensions exceed screen limits." }
        val frameOnly = bits.read(1)
        if (frameOnly == 0) bits.read(1)
        bits.read(1)
        var left = 0; var right = 0; var top = 0; var bottom = 0
        if (bits.read(1) == 1) { left = bits.ue(); right = bits.ue(); top = bits.ue(); bottom = bits.ue() }
        val width = columns * 16 - 2L * (left.toLong() + right)
        val height = (2 - frameOnly) * rows * 16 - 2L * (2 - frameOnly) * (top.toLong() + bottom)
        require(width in 2..VideoProtocol.MAX_WIDTH.toLong() && height in 2..VideoProtocol.MAX_HEIGHT.toLong() && width % 2 == 0L && height % 2 == 0L) { "Invalid cropped H.264 dimensions." }
        return width.toInt() to height.toInt()
    }

    private class RbspBits(private val data: ByteString, private var at: Int, private val end: Int) {
        private var current = 0
        private var remaining = 0
        private var zeroes = 0
        fun read(count: Int): Int {
            var result = 0
            repeat(count) {
                if (remaining == 0) {
                    require(at < end) { "Truncated H.264 SPS." }
                    var value = data[at++].toInt() and 255
                    if (zeroes >= 2 && value == 3) {
                        require(at < end) { "Truncated H.264 emulation prevention." }
                        value = data[at++].toInt() and 255
                        require(value <= 3) { "Invalid H.264 emulation prevention." }
                        zeroes = 0
                    }
                    zeroes = if (value == 0) zeroes + 1 else 0
                    current = value; remaining = 8
                }
                result = (result shl 1) or ((current shr --remaining) and 1)
            }
            return result
        }
        fun ue(): Int {
            var leading = 0
            while (read(1) == 0) { leading++; require(leading <= 20) { "Unbounded H.264 SPS value." } }
            return (1 shl leading) - 1 + read(leading)
        }
        fun se(): Int { val value = ue(); return if (value and 1 == 0) -(value / 2) else (value + 1) / 2 }
    }
}
