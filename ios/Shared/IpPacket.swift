import Foundation

/// Minimal IPv4 / UDP / TCP parsing and crafting — the Swift mirror of the
/// Android `IpPacket.kt` and the same logic the desktop proxy core uses.
/// Only IPv4 is handled; IPv6 and fragmented packets are dropped by callers.
enum IpPacket {
    static let protoTCP: UInt8 = 6
    static let protoUDP: UInt8 = 17

    struct Parsed {
        var src: [UInt8] // 4 bytes
        var dst: [UInt8]
        var protocolNum: UInt8
        var transportOffset: Int
        var totalLength: Int
    }

    static func parse(_ b: [UInt8]) -> Parsed? {
        guard b.count >= 20 else { return nil }
        let version = (b[0] >> 4) & 0x0F
        guard version == 4 else { return nil }
        let ihl = Int(b[0] & 0x0F) * 4
        guard ihl >= 20, b.count >= ihl else { return nil }
        let total = u16(b, 2)
        let frag = u16(b, 6)
        if frag & 0x2000 != 0 || frag & 0x1FFF != 0 { return nil } // fragmented
        return Parsed(
            src: Array(b[12..<16]),
            dst: Array(b[16..<20]),
            protocolNum: b[9],
            transportOffset: ihl,
            totalLength: min(total, b.count)
        )
    }

    static func srcPort(_ b: [UInt8], _ p: Parsed) -> Int { u16(b, p.transportOffset) }
    static func dstPort(_ b: [UInt8], _ p: Parsed) -> Int { u16(b, p.transportOffset + 2) }

    // MARK: - UDP

    static func udpPayloadRange(_ b: [UInt8], _ p: Parsed) -> Range<Int>? {
        let off = p.transportOffset
        guard p.totalLength >= off + 8 else { return nil }
        let len = u16(b, off + 4)
        guard len >= 8, off + len <= p.totalLength else { return nil }
        return (off + 8)..<(off + len)
    }

    static func buildUDP(src: [UInt8], dst: [UInt8], srcPort: Int, dstPort: Int, payload: Data) -> Data {
        let udpLen = 8 + payload.count
        var out = [UInt8](repeating: 0, count: 20 + udpLen)
        writeIpHeader(&out, total: 20 + udpLen, proto: protoUDP, src: src, dst: dst)
        putU16(&out, 20, srcPort)
        putU16(&out, 22, dstPort)
        putU16(&out, 24, udpLen)
        putU16(&out, 26, 0) // IPv4 UDP checksum may be zero
        out.replaceSubrange(28..<(28 + payload.count), with: payload)
        return Data(out)
    }

    // MARK: - TCP

    struct Tcp {
        var seq: UInt32
        var ack: UInt32
        var flags: UInt8
        var payloadOffset: Int
        var payloadEnd: Int
        var syn: Bool { flags & 0x02 != 0 }
        var ackFlag: Bool { flags & 0x10 != 0 }
        var fin: Bool { flags & 0x01 != 0 }
        var rst: Bool { flags & 0x04 != 0 }
        var payloadLen: Int { payloadEnd - payloadOffset }
    }

    static func parseTCP(_ b: [UInt8], _ p: Parsed) -> Tcp? {
        let off = p.transportOffset
        guard p.totalLength >= off + 20 else { return nil }
        let dataOff = Int((b[off + 12] >> 4) & 0x0F) * 4
        guard dataOff >= 20, off + dataOff <= p.totalLength else { return nil }
        return Tcp(
            seq: u32(b, off + 4), ack: u32(b, off + 8),
            flags: b[off + 13],
            payloadOffset: off + dataOff, payloadEnd: p.totalLength
        )
    }

    static func buildTCP(
        src: [UInt8], dst: [UInt8], srcPort: Int, dstPort: Int,
        seq: UInt32, ack: UInt32, flags: UInt8,
        payload: Data?, window: Int = 64240
    ) -> Data {
        let payloadLen = payload?.count ?? 0
        var out = [UInt8](repeating: 0, count: 40 + payloadLen)
        writeIpHeader(&out, total: 40 + payloadLen, proto: protoTCP, src: src, dst: dst)
        let o = 20
        putU16(&out, o, srcPort)
        putU16(&out, o + 2, dstPort)
        putU32(&out, o + 4, seq)
        putU32(&out, o + 8, ack)
        out[o + 12] = 5 << 4 // data offset = 5 words, no options
        out[o + 13] = flags
        putU16(&out, o + 14, window)
        if let payload {
            out.replaceSubrange((o + 20)..<(o + 20 + payloadLen), with: payload)
        }
        putU16(&out, o + 16, tcpChecksum(&out, src: src, dst: dst))
        return Data(out)
    }

    // MARK: - helpers

    private static func writeIpHeader(_ out: inout [UInt8], total: Int, proto: UInt8, src: [UInt8], dst: [UInt8]) {
        out[0] = 0x45 // version 4, IHL 5
        putU16(&out, 2, total)
        putU16(&out, 4, 0) // id
        putU16(&out, 6, 0x4000) // DF
        out[8] = 64 // TTL
        out[9] = proto
        out.replaceSubrange(12..<16, with: src)
        out.replaceSubrange(16..<20, with: dst)
        putU16(&out, 10, checksum(out, 0, 20))
    }

    private static func tcpChecksum(_ pkt: [UInt8], src: [UInt8], dst: [UInt8]) -> Int {
        var sum = 0
        sum += u16(src, 0) + u16(src, 2)
        sum += u16(dst, 0) + u16(dst, 2)
        sum += Int(protoTCP)
        sum += pkt.count - 20
        sum += rawSum(pkt, 20, pkt.count - 20)
        while sum >> 16 != 0 { sum = (sum & 0xFFFF) + (sum >> 16) }
        return ~sum & 0xFFFF
    }

    private static func rawSum(_ b: [UInt8], _ off: Int, _ len: Int) -> Int {
        var sum = 0
        var i = off
        let end = off + len
        while i + 1 < end {
            sum += u16(b, i)
            i += 2
        }
        if i < end { sum += Int(b[i]) << 8 }
        while sum >> 16 != 0 { sum = (sum & 0xFFFF) + (sum >> 16) }
        return sum
    }

    static func checksum(_ b: [UInt8], _ off: Int, _ len: Int) -> Int {
        ~rawSum(b, off, len) & 0xFFFF
    }

    static func u16(_ b: [UInt8], _ off: Int) -> Int {
        (Int(b[off]) << 8) | Int(b[off + 1])
    }

    static func u32(_ b: [UInt8], _ off: Int) -> UInt32 {
        (UInt32(b[off]) << 24) | (UInt32(b[off + 1]) << 16) | (UInt32(b[off + 2]) << 8) | UInt32(b[off + 3])
    }

    static func putU16(_ b: inout [UInt8], _ off: Int, _ v: Int) {
        b[off] = UInt8((v >> 8) & 0xFF)
        b[off + 1] = UInt8(v & 0xFF)
    }

    static func putU32(_ b: inout [UInt8], _ off: Int, _ v: UInt32) {
        b[off] = UInt8((v >> 24) & 0xFF)
        b[off + 1] = UInt8((v >> 16) & 0xFF)
        b[off + 2] = UInt8((v >> 8) & 0xFF)
        b[off + 3] = UInt8(v & 0xFF)
    }

    static func addrString(_ a: [UInt8]) -> String {
        a.map { String($0) }.joined(separator: ".")
    }
}
