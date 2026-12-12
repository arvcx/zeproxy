package com.zephyrproxy.android

import java.net.Inet4Address

/**
 * Minimal IPv4 / UDP / TCP header parsing and crafting.
 *
 * Only IPv4 is handled (Growtopia's traffic on Android is IPv4);
 * anything else (IPv6, fragments, ICMP, ...) is dropped by the caller.
 * Checksums we craft ourselves must be correct; received checksums are
 * not verified — the forwarded sockets do that job for us.
 */
object IpPacket {
    const val PROTO_TCP = 6
    const val PROTO_UDP = 17

    class Parsed(
        val src: Inet4Address,
        val dst: Inet4Address,
        val protocol: Int,
        /** Offset of the transport header inside the IP packet. */
        val transportOffset: Int,
        val ipTotalLength: Int,
    ) {
        fun srcPort(b: ByteArray) = u16(b, transportOffset)
        fun dstPort(b: ByteArray) = u16(b, transportOffset + 2)
    }

    fun parse(b: ByteArray, length: Int): Parsed? {
        if (length < 20) return null
        val version = (b[0].toInt() shr 4) and 0x0F
        if (version != 4) return null
        val ihl = (b[0].toInt() and 0x0F) * 4
        if (ihl < 20 || length < ihl) return null
        val total = u16(b, 2)
        val frag = u16(b, 6)
        if (frag and 0x2000 != 0 || frag and 0x1FFF != 0) return null // fragmented: drop
        val proto = b[9].toInt() and 0xFF
        return Parsed(
            src = addr(b, 12),
            dst = addr(b, 16),
            protocol = proto,
            transportOffset = ihl,
            ipTotalLength = minOf(total, length),
        )
    }

    // ---- UDP ----

    /** UDP payload range inside [b] for a parsed packet, or null if malformed. */
    fun udpPayloadRange(b: ByteArray, p: Parsed): IntRange? {
        val off = p.transportOffset
        if (p.ipTotalLength < off + 8) return null
        val len = u16(b, off + 4)
        if (len < 8 || off + len > p.ipTotalLength) return null
        return (off + 8) until (off + len)
    }

    fun buildUdp(
        src: Inet4Address, dst: Inet4Address,
        srcPort: Int, dstPort: Int,
        payload: ByteArray, payloadOff: Int, payloadLen: Int,
    ): ByteArray {
        val udpLen = 8 + payloadLen
        val total = 20 + udpLen
        val out = ByteArray(total)
        writeIpHeader(out, total, PROTO_UDP, src, dst)
        putU16(out, 20, srcPort)
        putU16(out, 22, dstPort)
        putU16(out, 24, udpLen)
        putU16(out, 26, 0) // IPv4 UDP checksum may be zero
        System.arraycopy(payload, payloadOff, out, 28, payloadLen)
        return out
    }

    // ---- TCP ----

    class Tcp(
        val seq: Long, val ack: Long, val flags: Int,
        val payloadOffset: Int, val payloadEnd: Int,
    ) {
        val syn get() = flags and 0x02 != 0
        val ackFlag get() = flags and 0x10 != 0
        val fin get() = flags and 0x01 != 0
        val rst get() = flags and 0x04 != 0
        val payloadLen get() = payloadEnd - payloadOffset
    }

    fun parseTcp(b: ByteArray, p: Parsed): Tcp? {
        val off = p.transportOffset
        if (p.ipTotalLength < off + 20) return null
        val dataOff = ((b[off + 12].toInt() shr 4) and 0x0F) * 4
        if (dataOff < 20 || off + dataOff > p.ipTotalLength) return null
        return Tcp(
            seq = u32(b, off + 4),
            ack = u32(b, off + 8),
            flags = b[off + 13].toInt() and 0xFF,
            payloadOffset = off + dataOff,
            payloadEnd = p.ipTotalLength,
        )
    }

    fun buildTcp(
        src: Inet4Address, dst: Inet4Address,
        srcPort: Int, dstPort: Int,
        seq: Long, ack: Long, flags: Int,
        payload: ByteArray?, payloadOff: Int, payloadLen: Int,
        window: Int = 64240,
    ): ByteArray {
        val total = 20 + 20 + payloadLen
        val out = ByteArray(total)
        writeIpHeader(out, total, PROTO_TCP, src, dst)
        val o = 20
        putU16(out, o, srcPort)
        putU16(out, o + 2, dstPort)
        putU32(out, o + 4, seq)
        putU32(out, o + 8, ack)
        out[o + 12] = (5 shl 4).toByte() // data offset = 5 words, no options
        out[o + 13] = flags.toByte()
        putU16(out, o + 14, window)
        putU16(out, o + 16, 0)
        putU16(out, o + 18, 0)
        if (payload != null && payloadLen > 0) {
            System.arraycopy(payload, payloadOff, out, o + 20, payloadLen)
        }
        putU16(out, o + 16, tcpChecksum(out, src, dst))
        return out
    }

    // ---- helpers ----

    private fun writeIpHeader(out: ByteArray, total: Int, proto: Int, src: Inet4Address, dst: Inet4Address) {
        out[0] = 0x45 // version 4, IHL 5 (no options)
        out[1] = 0
        putU16(out, 2, total)
        putU16(out, 4, 0) // id: we do not fragment, receivers accept 0
        putU16(out, 6, 0x4000) // DF
        out[8] = 64 // TTL
        out[9] = proto.toByte()
        System.arraycopy(src.address, 0, out, 12, 4)
        System.arraycopy(dst.address, 0, out, 16, 4)
        putU16(out, 10, 0)
        putU16(out, 10, checksum(out, 0, 20))
    }

    private fun tcpChecksum(pkt: ByteArray, src: Inet4Address, dst: Inet4Address): Int {
        // Pseudo-header (src, dst, protocol, TCP length) + segment, folded once.
        var sum = 0
        sum += u16(src.address, 0) + u16(src.address, 2)
        sum += u16(dst.address, 0) + u16(dst.address, 2)
        sum += PROTO_TCP
        sum += pkt.size - 20
        sum += rawSum(pkt, 20, pkt.size - 20)
        while (sum shr 16 != 0) sum = (sum and 0xFFFF) + (sum shr 16)
        return sum.inv() and 0xFFFF
    }

    /** Folded (not yet inverted) one's-complement sum over [off, off+len). */
    private fun rawSum(b: ByteArray, off: Int, len: Int): Int {
        var sum = 0
        var i = off
        val end = off + len
        while (i + 1 < end) {
            sum += u16(b, i)
            i += 2
        }
        if (i < end) sum += (b[i].toInt() and 0xFF) shl 8
        while (sum shr 16 != 0) sum = (sum and 0xFFFF) + (sum shr 16)
        return sum
    }

    /** One's-complement checksum over [off, off+len) of [b]; odd tail padded with a zero byte. */
    fun checksum(b: ByteArray, off: Int, len: Int): Int = rawSum(b, off, len).inv() and 0xFFFF

    fun u16(b: ByteArray, off: Int) =
        ((b[off].toInt() and 0xFF) shl 8) or (b[off + 1].toInt() and 0xFF)

    fun u32(b: ByteArray, off: Int): Long =
        ((b[off].toLong() and 0xFF) shl 24) or
            ((b[off + 1].toLong() and 0xFF) shl 16) or
            ((b[off + 2].toLong() and 0xFF) shl 8) or
            (b[off + 3].toLong() and 0xFF)

    fun putU16(b: ByteArray, off: Int, v: Int) {
        b[off] = (v shr 8).toByte()
        b[off + 1] = v.toByte()
    }

    fun putU32(b: ByteArray, off: Int, v: Long) {
        b[off] = (v shr 24).toByte()
        b[off + 1] = (v shr 16).toByte()
        b[off + 2] = (v shr 8).toByte()
        b[off + 3] = v.toByte()
    }

    private fun addr(b: ByteArray, off: Int): Inet4Address =
        Inet4Address.getByAddress(b.copyOfRange(off, off + 4)) as Inet4Address
}
