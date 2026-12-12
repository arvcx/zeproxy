package com.zephyrproxy.android

import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.Inet4Address
import java.util.concurrent.ConcurrentHashMap

/**
 * UDP NAT relay: one real [DatagramSocket] per tunneled flow, protected from
 * the VPN so its own traffic is not captured again.
 *
 * This is where interception happens for the game traffic: every UDP
 * datagram from the client arrives here first (and is logged), then is
 * forwarded to the real destination; replies are written back into the TUN.
 * Packet modification hooks (the port of the desktop interceptor) belong in
 * [onClientDatagram] / the reply path below.
 */
class UdpRelay(
    private val protectSocket: (DatagramSocket) -> Boolean,
    private val writeToTun: (ByteArray) -> Unit,
) {
    private class Flow(
        val socket: DatagramSocket,
        val clientAddr: Inet4Address, val clientPort: Int,
        val serverAddr: Inet4Address, val serverPort: Int,
        @Volatile var lastSeenMs: Long = System.currentTimeMillis(),
    )

    private val flows = ConcurrentHashMap<String, Flow>()

    fun onPacket(parsed: IpPacket.Parsed, packet: ByteArray) {
        val range = IpPacket.udpPayloadRange(packet, parsed) ?: return
        val key = "${parsed.src.hostAddress}:${parsed.srcPort(packet)}->${parsed.dst.hostAddress}:${parsed.dstPort(packet)}"
        var flow = flows[key]
        if (flow == null) {
            val socket = DatagramSocket()
            if (!protectSocket(socket)) {
                PacketLog.add("UDP protect refused, dropping flow $key")
                android.util.Log.w("ZephyrProxy", "UDP protect refused: $key")
                socket.close()
                return
            }
            socket.connect(parsed.dst, parsed.dstPort(packet))
            flow = Flow(socket, parsed.src, parsed.srcPort(packet), parsed.dst, parsed.dstPort(packet))
            flows[key] = flow
            PacketLog.add("UDP flow $key opened")
            startReplyThread(key, flow)
        }
        flow.lastSeenMs = System.currentTimeMillis()
        val payload = packet.copyOfRange(range.first, range.last + 1)
        try {
            flow.socket.send(DatagramPacket(payload, payload.size))
        } catch (e: Exception) {
            PacketLog.add("UDP send failed ($key): ${e.message}")
            closeFlow(key, flow)
        }
    }

    private fun startReplyThread(key: String, flow: Flow) {
        Thread {
            val buf = ByteArray(65535)
            while (!flow.socket.isClosed) {
                val reply = DatagramPacket(buf, buf.size)
                try {
                    flow.socket.receive(reply)
                } catch (e: Exception) {
                    break
                }
                flow.lastSeenMs = System.currentTimeMillis()
                try {
                    writeToTun(
                        IpPacket.buildUdp(
                            src = flow.serverAddr, dst = flow.clientAddr,
                            srcPort = flow.serverPort, dstPort = flow.clientPort,
                            payload = reply.data, payloadOff = 0, payloadLen = reply.length,
                        )
                    )
                } catch (e: Exception) {
                    break
                }
            }
            closeFlow(key, flow)
        }.apply { isDaemon = true; name = "udp-reply-$key" }.start()
    }

    /** Close flows idle for over a minute; called lazily from the packet loop. */
    fun sweep() {
        val now = System.currentTimeMillis()
        for ((key, flow) in flows) {
            if (now - flow.lastSeenMs > 60_000) closeFlow(key, flow)
        }
    }

    private fun closeFlow(key: String, flow: Flow) {
        if (flows.remove(key, flow)) {
            try { flow.socket.close() } catch (_: Exception) {
            }
        }
    }

    fun closeAll() {
        for ((key, flow) in flows) closeFlow(key, flow)
    }
}
