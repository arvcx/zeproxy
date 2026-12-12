import Network
import NetworkExtension
import os

/// iOS counterpart of the Android VpnService relay.
///
/// A packet tunnel captures the device's traffic as raw IP packets through
/// `packetFlow`. Every packet passes through the UDP/TCP relays below before
/// it is forwarded with NWConnection — that pass-through point is the
/// interception point, mirroring `UdpRelay`/`TcpRelay` on Android and the
/// ENet bridge on desktop.
///
/// Scope of this first version:
/// - UDP (ENet gameplay) and TCP are forwarded, with per-flow logging;
/// - the TCP relay is the same simplified one as Android (explicit seq/ack
///   tracking, no retransmission queue / SACK / window scaling);
/// - HTTPS interception (server_data.php) is NOT done yet;
/// - iOS tunnels capture ALL device traffic — there is no per-app filter
///   like Android's addAllowedApplication.
final class PacketTunnelProvider: NEPacketTunnelProvider {
    private let log = Logger(subsystem: "com.zephyrproxy.tunnel", category: "relay")
    private let queue = DispatchQueue(label: "com.zephyrproxy.tunnel.relay")
    private var udpFlows: [String: NWConnection] = [:]

    private final class TcpFlow {
        let clientAddr: [UInt8]
        let clientPort: Int
        let serverAddr: [UInt8]
        let serverPort: Int
        var connection: NWConnection?
        var ready = false
        var clientNext: UInt32 = 0 // next client seq we expect (ISN+1 after SYN)
        var serverNext: UInt32 = 0 // our ISN; advances with data we send
        var pending = Data() // client payload buffered until the connection is ready
        var closed = false

        init(clientAddr: [UInt8], clientPort: Int, serverAddr: [UInt8], serverPort: Int) {
            self.clientAddr = clientAddr
            self.clientPort = clientPort
            self.serverAddr = serverAddr
            self.serverPort = serverPort
        }

        var key: String {
            "\(IpPacket.addrString(clientAddr)):$clientPort->\(IpPacket.addrString(serverAddr)):$serverPort"
        }
    }

    private var tcpFlows: [String: TcpFlow] = [:]

    // MARK: - Tunnel lifecycle

    override func startTunnel(options: [String: NSObject]?, completionHandler: @escaping (Error?) -> Void) {
        let settings = NEPacketTunnelNetworkSettings(tunnelRemoteAddress: "10.111.222.1")
        let ipv4 = NEIPv4Settings(addresses: ["10.111.222.1"], subnetMasks: ["255.255.255.252"])
        ipv4.includedRoutes = [NEIPv4Route.default()]
        settings.ipv4Settings = ipv4
        settings.mtu = 1500
        settings.dnsSettings = NEDNSSettings(servers: ["1.1.1.1"])
        setTunnelNetworkSettings(settings) { [weak self] error in
            guard let self else { completionHandler(error); return }
            if error == nil {
                self.log.info("tunnel started")
                self.readLoop()
            }
            completionHandler(error)
        }
    }

    override func stopTunnel(with reason: NEProviderStopReason, completionHandler: @escaping () -> Void) {
        queue.sync {
            for (_, conn) in udpFlows { conn.cancel() }
            for (_, flow) in tcpFlows { flow.closed = true; flow.connection?.cancel() }
            udpFlows.removeAll()
            tcpFlows.removeAll()
        }
        log.info("tunnel stopped (reason: \(reason.rawValue))")
        completionHandler()
    }

    // MARK: - Packet loop

    private func readLoop() {
        packetFlow.readPackets { [weak self] packets, protocols in
            guard let self else { return }
            self.queue.async {
                for (i, pkt) in packets.enumerated() {
                    // Protocols: AF_INET == 2
                    guard protocols[i].int32Value == 2 else { continue }
                    self.process([UInt8](pkt))
                }
            }
            self.readLoop()
        }
    }

    private func writePacket(_ data: Data) {
        // AF_INET == 2
        packetFlow.writePackets([data], withProtocols: [NSNumber(value: 2)])
    }

    private func process(_ bytes: [UInt8]) {
        guard let parsed = IpPacket.parse(bytes) else { return }
        switch parsed.protocolNum {
        case IpPacket.protoUDP:
            handleUDP(parsed, bytes)
        case IpPacket.protoTCP:
            handleTCP(parsed, bytes)
        default:
            break // ICMP and everything else: dropped for now
        }
    }

    private func endpoint(addr: [UInt8], port: Int) -> Network.NWEndpoint {
        let ip = Network.NWEndpoint.IPv4Address((addr[0], addr[1], addr[2], addr[3]))
        return .hostPort(host: ip, port: Network.NWEndpoint.Port(rawValue: UInt16(port))!)
    }

    // MARK: - UDP relay

    private func handleUDP(_ p: IpPacket.Parsed, _ bytes: [UInt8]) {
        guard let range = IpPacket.udpPayloadRange(bytes, p) else { return }
        let srcPort = IpPacket.srcPort(bytes, p)
        let dstPort = IpPacket.dstPort(bytes, p)
        let key = "\(IpPacket.addrString(p.src)):\(srcPort)->\(IpPacket.addrString(p.dst)):\(dstPort)"
        if udpFlows[key] == nil {
            let conn = NWConnection(to: endpoint(addr: p.dst, port: dstPort), using: .udp)
            udpFlows[key] = conn
            log.info("UDP flow \(key) opened")
            conn.stateUpdateHandler = { [weak self] (state: Network.NWConnection.State) in
                if case .failed(let err) = state {
                    self?.log.error("UDP flow \(key) failed: \(err.localizedDescription)")
                    self?.queue.async { self?.udpFlows[key]?.cancel(); self?.udpFlows[key] = nil }
                }
            }
            conn.start(queue: queue)
            udpReceiveLoop(conn, key: key, serverAddr: p.dst, serverPort: dstPort, clientAddr: p.src, clientPort: srcPort)
        }
        let payload = Data(bytes[range])
        udpFlows[key]?.send(content: payload, completion: .contentProcessed { _ in })
    }

    private func udpReceiveLoop(_ conn: NWConnection, key: String, serverAddr: [UInt8], serverPort: Int, clientAddr: [UInt8], clientPort: Int) {
        conn.receive(minimumIncompleteLength: 1, maximumLength: 65535) { [weak self] data, _, _, error in
            guard let self else { return }
            if let data, !data.isEmpty {
                self.writePacket(IpPacket.buildUDP(src: serverAddr, dst: clientAddr, srcPort: serverPort, dstPort: clientPort, payload: data))
            }
            if error == nil {
                self.udpReceiveLoop(conn, key: key, serverAddr: serverAddr, serverPort: serverPort, clientAddr: clientAddr, clientPort: clientPort)
            } else {
                self.queue.async { self.udpFlows[key] = nil }
            }
        }
    }

    // MARK: - TCP relay (simplified, mirrors Android TcpRelay)

    private func handleTCP(_ p: IpPacket.Parsed, _ bytes: [UInt8]) {
        guard let tcp = IpPacket.parseTCP(bytes, p) else { return }
        let clientPort = IpPacket.srcPort(bytes, p)
        let serverPort = IpPacket.dstPort(bytes, p)
        let key = "\(IpPacket.addrString(p.src)):\(clientPort)->\(IpPacket.addrString(p.dst)):\(serverPort)"
        if tcp.syn && !tcp.ackFlag {
            onSyn(key: key, p: p, clientPort: clientPort, serverPort: serverPort, tcp: tcp)
        } else if tcp.rst {
            closeTcp(key: key)
        } else if let flow = tcpFlows[key] {
            onTcpData(flow: flow, tcp: tcp, bytes: bytes)
        }
    }

    private func onSyn(key: String, p: IpPacket.Parsed, clientPort: Int, serverPort: Int, tcp: IpPacket.Tcp) {
        guard tcpFlows[key] == nil else { return } // retransmitted SYN
        let flow = TcpFlow(clientAddr: p.src, clientPort: clientPort, serverAddr: p.dst, serverPort: serverPort)
        flow.clientNext = tcp.seq &+ 1
        flow.serverNext = UInt32.random(in: 1..<(1 << 30))
        tcpFlows[key] = flow
        // SYN-ACK; SYN consumes one seq number.
        writePacket(IpPacket.buildTCP(
            src: flow.serverAddr, dst: flow.clientAddr,
            srcPort: flow.serverPort, dstPort: flow.clientPort,
            seq: flow.serverNext, ack: flow.clientNext, flags: 0x12, payload: nil
        ))
        flow.serverNext &+= 1

        let conn = NWConnection(to: endpoint(addr: p.dst, port: serverPort), using: .tcp)
        flow.connection = conn
        conn.stateUpdateHandler = { [weak self] (state: Network.NWConnection.State) in
            guard let self else { return }
            switch state {
            case .ready:
                self.queue.async {
                    flow.ready = true
                    self.log.info("TCP flow \(key) opened")
                    if !flow.pending.isEmpty {
                        conn.send(content: flow.pending, completion: .contentProcessed { _ in })
                        flow.pending.removeAll()
                    }
                    self.tcpReceiveLoop(flow)
                }
            case .failed(let err):
                self.log.error("TCP connect failed (\(key)): \(err.localizedDescription)")
                self.queue.async { self.closeTcp(key: key) }
            default:
                break
            }
        }
        conn.start(queue: queue)
    }

    private func onTcpData(flow: TcpFlow, tcp: IpPacket.Tcp, bytes: [UInt8]) {
        if flow.closed { return }
        if tcp.payloadLen > 0 {
            // Trim already-forwarded retransmissions, then forward the rest
            // (or buffer until the upstream connection is ready).
            let skip = tcp.seq >= flow.clientNext ? 0 : Int(flow.clientNext &- tcp.seq)
            if skip < tcp.payloadLen {
                let payload = Data(bytes[(tcp.payloadOffset + skip)..<tcp.payloadEnd])
                if flow.ready {
                    if !flow.pending.isEmpty {
                        flow.connection?.send(content: flow.pending, completion: .contentProcessed { _ in })
                        flow.pending.removeAll()
                    }
                    flow.connection?.send(content: payload, completion: .contentProcessed { _ in })
                } else {
                    flow.pending.append(payload)
                }
                flow.clientNext = tcp.seq &+ UInt32(tcp.payloadLen)
            }
            sendAck(flow)
        }
        if tcp.fin {
            flow.clientNext = tcp.seq &+ UInt32(tcp.payloadLen) &+ 1 // FIN consumes one seq
            sendAck(flow)
            flow.connection?.cancel() // half-close: reply side ends with our FIN below
        }
    }

    private func tcpReceiveLoop(_ flow: TcpFlow) {
        guard let conn = flow.connection, !flow.closed else { return }
        conn.receive(minimumIncompleteLength: 1, maximumLength: 1400) { [weak self] data, _, isComplete, error in
            guard let self else { return }
            if let data, !data.isEmpty {
                self.writePacket(IpPacket.buildTCP(
                    src: flow.serverAddr, dst: flow.clientAddr,
                    srcPort: flow.serverPort, dstPort: flow.clientPort,
                    seq: flow.serverNext, ack: flow.clientNext, flags: 0x18, payload: data
                ))
                flow.serverNext &+= UInt32(data.count)
            }
            if isComplete || error != nil {
                if !flow.closed {
                    self.writePacket(IpPacket.buildTCP(
                        src: flow.serverAddr, dst: flow.clientAddr,
                        srcPort: flow.serverPort, dstPort: flow.clientPort,
                        seq: flow.serverNext, ack: flow.clientNext, flags: 0x11, payload: nil
                    ))
                }
                self.queue.async { self.closeTcp(key: flow.key) }
            } else {
                self.tcpReceiveLoop(flow)
            }
        }
    }

    private func sendAck(_ flow: TcpFlow) {
        writePacket(IpPacket.buildTCP(
            src: flow.serverAddr, dst: flow.clientAddr,
            srcPort: flow.serverPort, dstPort: flow.clientPort,
            seq: flow.serverNext, ack: flow.clientNext, flags: 0x10, payload: nil
        ))
    }

    private func closeTcp(key: String) {
        guard let flow = tcpFlows.removeValue(forKey: key) else { return }
        flow.closed = true
        flow.connection?.cancel()
    }
}
