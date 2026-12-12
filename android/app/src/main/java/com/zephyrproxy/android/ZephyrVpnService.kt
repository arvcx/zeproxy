package com.zephyrproxy.android

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.net.VpnService
import android.os.Build
import android.os.ParcelFileDescriptor
import java.io.FileInputStream
import java.io.FileOutputStream
import java.net.DatagramSocket
import java.net.Socket

/**
 * Android counterpart of the desktop proxy core.
 *
 * Desktop: hosts redirect + local HTTPS server + ENet bridge on the PC.
 * Android: a [VpnService] TUN interface captures the game's traffic on the
 * device itself, and every packet passes through [UdpRelay] / [TcpRelay]
 * before it is forwarded — that pass-through point is the interception
 * point where desktop features (packet logging, modification hooks, the
 * in-game commands) will be ported.
 *
 * Scope of this first version (see ANDROID.md):
 * - UDP (ENet gameplay) and TCP are forwarded untouched, with logging;
 * - HTTPS server_data interception is NOT done yet — the game still talks
 *   to the real login server directly through the relayed TCP flow.
 */
class ZephyrVpnService : VpnService() {
    private var tun: ParcelFileDescriptor? = null
    private var tunOut: FileOutputStream? = null
    private var running = false
    private var udpRelay: UdpRelay? = null
    private var tcpRelay: TcpRelay? = null
    private val tunWriteLock = Any()
    private val readThreadLock = Any()
    private var readThread: Thread? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> stopVpn()
            else -> {
                val targetPackage = intent?.getStringExtra(EXTRA_TARGET_PACKAGE)?.takeIf { it.isNotBlank() }
                startVpn(targetPackage)
            }
        }
        return START_NOT_STICKY
    }

    override fun onRevoke() {
        stopVpn()
    }

    override fun onDestroy() {
        stopVpn()
    }

    private fun startVpn(targetPackage: String?) {
        if (running) return
        val builder = Builder()
            .setSession("ZephyrProxy")
            .addAddress(VPN_ADDR, 30)
            .addRoute("0.0.0.0", 0)
            .addDnsServer("1.1.1.1")
            .setMtu(1500)
        if (targetPackage != null) {
            try {
                builder.addAllowedApplication(targetPackage)
            } catch (e: PackageManager.NameNotFoundException) {
                PacketLog.add("Package not found, capturing all apps: ${e.message}")
            }
        }
        val fd = builder.establish()
        if (fd == null) {
            PacketLog.add("Failed to establish VPN interface")
            stopSelf()
            return
        }
        tun = fd
        tunOut = FileOutputStream(fd.fileDescriptor)
        udpRelay = UdpRelay(
            protectSocket = { s: DatagramSocket -> protect(s) },
            writeToTun = { pkt -> writePacket(pkt) },
        )
        tcpRelay = TcpRelay(
            protectSocket = { s: Socket -> protect(s) },
            writeToTun = { pkt -> writePacket(pkt) },
        )
        running = true
        isRunning = true
        showNotification()
        PacketLog.add("VPN started${targetPackage?.let { " (app: $it)" } ?: ""}")
        startReadLoop(fd)
    }

    private fun startReadLoop(fd: ParcelFileDescriptor) {
        val thread = Thread {
            val input = FileInputStream(fd.fileDescriptor)
            val buffer = ByteArray(32767)
            var lastSweep = 0L
            try {
                while (running) {
                    val n = input.read(buffer)
                    if (n < 0) break
                    if (n == 0) continue
                    val parsed = IpPacket.parse(buffer, n) ?: continue
                    when (parsed.protocol) {
                        IpPacket.PROTO_UDP -> {
                            val range = IpPacket.udpPayloadRange(buffer, parsed)
                            PacketLog.add(
                                "UDP ${parsed.src.hostAddress}:${parsed.srcPort(buffer)} -> " +
                                    "${parsed.dst.hostAddress}:${parsed.dstPort(buffer)} " +
                                    "len=${range?.last?.plus(1)?.minus(range.first) ?: 0}"
                            )
                            udpRelay?.onPacket(parsed, buffer.copyOf(n))
                        }
                        IpPacket.PROTO_TCP -> {
                            PacketLog.add(
                                "TCP ${parsed.src.hostAddress}:${parsed.srcPort(buffer)} -> " +
                                    "${parsed.dst.hostAddress}:${parsed.dstPort(buffer)}"
                            )
                            tcpRelay?.onPacket(parsed, buffer.copyOf(n))
                        }
                        else -> {
                            // ICMP and everything else: dropped for now.
                        }
                    }
                    val now = System.currentTimeMillis()
                    if (now - lastSweep > 30_000) {
                        lastSweep = now
                        udpRelay?.sweep()
                    }
                }
            } catch (e: Exception) {
                if (running) PacketLog.add("Packet loop ended: ${e.message}")
            }
        }
        thread.isDaemon = true
        thread.name = "zephyr-vpn-read"
        synchronized(readThreadLock) { readThread = thread }
        thread.start()
    }

    private fun writePacket(packet: ByteArray) {
        val out = tunOut ?: return
        synchronized(tunWriteLock) {
            try {
                out.write(packet)
                out.flush()
            } catch (_: Exception) {
                // TUN is closing; the read loop will notice and exit.
            }
        }
    }

    private fun stopVpn() {
        if (!running && tun == null) {
            stopSelf()
            return
        }
        running = false
        isRunning = false
        udpRelay?.closeAll()
        tcpRelay?.closeAll()
        try { tunOut?.close() } catch (_: Exception) {
        }
        try { tun?.close() } catch (_: Exception) {
        }
        tunOut = null
        tun = null
        synchronized(readThreadLock) {
            readThread?.interrupt()
            readThread = null
        }
        PacketLog.add("VPN stopped")
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    private fun showNotification() {
        val channelId = "zephyrproxy_vpn"
        val manager = getSystemService(NotificationManager::class.java)
        if (Build.VERSION.SDK_INT >= 26) {
            manager.createNotificationChannel(
                NotificationChannel(channelId, "ZephyrProxy VPN", NotificationManager.IMPORTANCE_LOW)
            )
        }
        val notification = Notification.Builder(this, channelId)
            .setContentTitle("ZephyrProxy")
            .setContentText("Intercepting game traffic on this device")
            .setSmallIcon(android.R.drawable.ic_lock_lock)
            .setOngoing(true)
            .build()
        if (Build.VERSION.SDK_INT >= 34) {
            startForeground(NOTIF_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
        } else {
            startForeground(NOTIF_ID, notification)
        }
    }

    companion object {
        const val ACTION_START = "com.zephyrproxy.android.START"
        const val ACTION_STOP = "com.zephyrproxy.android.STOP"
        const val EXTRA_TARGET_PACKAGE = "target_package"
        private const val VPN_ADDR = "10.111.222.1"
        private const val NOTIF_ID = 1

        @Volatile var isRunning = false
            private set

        fun startIntent(context: Context, targetPackage: String?): Intent =
            Intent(context, ZephyrVpnService::class.java).apply {
                action = ACTION_START
                if (!targetPackage.isNullOrBlank()) putExtra(EXTRA_TARGET_PACKAGE, targetPackage)
            }

        fun stopIntent(context: Context): Intent =
            Intent(context, ZephyrVpnService::class.java).apply { action = ACTION_STOP }
    }
}
