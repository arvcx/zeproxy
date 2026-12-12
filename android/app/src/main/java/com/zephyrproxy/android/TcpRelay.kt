package com.zephyrproxy.android

import java.io.OutputStream
import java.net.Inet4Address
import java.net.Socket
import java.util.concurrent.ConcurrentHashMap
import kotlin.random.Random

/**
 * Simplified userspace TCP relay, enough for the game's short HTTPS flows
 * (server_data.php, dashboard): one real socket per tunneled flow.
 *
 * Deliberately minimal, and worth knowing:
 * - no retransmission queue, no SACK, no window scaling, no TCP options
 *   in the segments we craft (20-byte headers only);
 * - server data is re-segmented at 1400 bytes so it fits one TUN packet;
 * - sequence numbers are tracked explicitly, which is the part that must
 *   stay correct or the client stack drops our segments silently.
 *
 * The UDP path (actual gameplay) does not depend on any of this.
 */
class TcpRelay(
    private val protectSocket: (Socket) -> Boolean,
    private val writeToTun: (ByteArray) -> Unit,
) {
    private class Flow(
        val clientAddr: Inet4Address, val clientPort: Int,
        val serverAddr: Inet4Address, val serverPort: Int,
    ) {
        var socket: Socket? = null
        var out: OutputStream? = null
        @Volatile var clientNext: Long = 0 // next client seq we expect (ISN+1 after SYN)
        @Volatile var serverNext: Long = 0 // our ISN; advances with data we send
        @Volatile var closed = false
        val outLock = Any()
    }

    private val flows = ConcurrentHashMap<String, Flow>()

    fun onPacket(parsed: IpPacket.Parsed, packet: ByteArray) {
        val tcp = IpPacket.parseTcp(packet, parsed) ?: return
        val clientPort = parsed.srcPort(packet)
        val serverPort = parsed.dstPort(packet)
        val key = "${parsed.src.hostAddress}:$clientPort->${parsed.dst.hostAddress}:$serverPort"
        when {
            tcp.syn && !tcp.ackFlag -> onSyn(key, parsed, clientPort, serverPort, tcp)
            tcp.rst -> flows.remove(key)?.let { closeFlow(it) }
            else -> onData(parsed, tcp, packet, flows[key])
        }
    }

    private fun onSyn(key: String, parsed: IpPacket.Parsed, clientPort: Int, serverPort: Int, tcp: IpPacket.Tcp) {
        if (flows.containsKey(key)) return // retransmitted SYN
        val flow = Flow(parsed.src, clientPort, parsed.dst, serverPort)
        flow.clientNext = tcp.seq + 1
        flow.serverNext = Random.nextLong(1L shl 30)
        flows[key] = flow
        // SYN-ACK: our seq = serverNext, ack = client ISN+1. SYN consumes one seq.
        writeToTun(
            IpPacket.buildTcp(
                flow.serverAddr, flow.clientAddr, flow.serverPort, flow.clientPort,
                seq = flow.serverNext, ack = flow.clientNext,
                flags = 0x12, // SYN|ACK
                payload = null, payloadOff = 0, payloadLen = 0,
            )
        )
        flow.serverNext += 1
        Thread {
            try {
                val socket = Socket(flow.serverAddr, flow.serverPort)
                if (!protectSocket(socket)) {
                    socket.close(); closeFlow(flow); return@Thread
                }
                synchronized(flow.outLock) {
                    flow.socket = socket
                    flow.out = socket.getOutputStream()
                }
                PacketLog.add("TCP flow $key opened")
                pumpServerToClient(flow, socket.getInputStream())
            } catch (e: Exception) {
                if (!flow.closed) PacketLog.add("TCP connect failed ($key): ${e.message}")
                closeFlow(flow)
            }
        }.apply { isDaemon = true; name = "tcp-connect-$key" }.start()
    }

    private fun onData(parsed: IpPacket.Parsed, tcp: IpPacket.Tcp, packet: ByteArray, flow: Flow?) {
        flow ?: return
        if (flow.closed) return
        if (tcp.payloadLen > 0) {
            val out = flow.out
            if (out != null) {
                // Trim already-forwarded retransmissions, then forward the rest.
                val skip = when {
                    tcp.seq >= flow.clientNext -> 0
                    else -> (flow.clientNext - tcp.seq).toInt()
                }
                if (skip < tcp.payloadLen) {
                    try {
                        synchronized(flow.outLock) {
                            out.write(packet, tcp.payloadOffset + skip, tcp.payloadLen - skip)
                            out.flush()
                        }
                        flow.clientNext = tcp.seq + tcp.payloadLen
                    } catch (e: Exception) {
                        closeFlow(flow); return
                    }
                }
            }
            sendAck(flow)
        }
        if (tcp.fin) {
            flow.clientNext = tcp.seq + tcp.payloadLen + 1 // FIN consumes one seq
            sendAck(flow)
            try { flow.socket?.shutdownOutput() } catch (_: Exception) {
            }
        }
        // Pure ACKs need no action: acks for our data just retire it, and we
        // keep no retransmission queue (documented limitation above).
    }

    private fun pumpServerToClient(flow: Flow, input: java.io.InputStream) {
        val buf = ByteArray(1400)
        try {
            while (!flow.closed) {
                val n = input.read(buf)
                if (n < 0) break
                if (n == 0) continue
                writeToTun(
                    IpPacket.buildTcp(
                        flow.serverAddr, flow.clientAddr, flow.serverPort, flow.clientPort,
                        seq = flow.serverNext, ack = flow.clientNext,
                        flags = 0x18, // PSH|ACK
                        payload = buf, payloadOff = 0, payloadLen = n,
                    )
                )
                flow.serverNext += n
            }
        } catch (_: Exception) {
            // socket closed under us; normal on teardown
        }
        if (!flow.closed) {
            // FIN from the server side: FIN|ACK, then we are done with this flow.
            writeToTun(
                IpPacket.buildTcp(
                    flow.serverAddr, flow.clientAddr, flow.serverPort, flow.clientPort,
                    seq = flow.serverNext, ack = flow.clientNext,
                    flags = 0x11, // FIN|ACK
                    payload = null, payloadOff = 0, payloadLen = 0,
                )
            )
        }
        closeFlow(flow)
    }

    private fun sendAck(flow: Flow) {
        writeToTun(
            IpPacket.buildTcp(
                flow.serverAddr, flow.clientAddr, flow.serverPort, flow.clientPort,
                seq = flow.serverNext, ack = flow.clientNext,
                flags = 0x10, // ACK
                payload = null, payloadOff = 0, payloadLen = 0,
            )
        )
    }

    private fun closeFlow(flow: Flow) {
        if (flow.closed) return
        flow.closed = true
        val key = "${flow.clientAddr.hostAddress}:${flow.clientPort}->${flow.serverAddr.hostAddress}:${flow.serverPort}"
        flows.remove(key, flow)
        try { flow.socket?.close() } catch (_: Exception) {
        }
    }

    fun closeAll() {
        for ((_, flow) in flows) closeFlow(flow)
        flows.clear()
    }
}
