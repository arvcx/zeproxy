package com.zephyrproxy.android

/**
 * Tiny ring-buffer log shared between the VPN service and the UI.
 * The service writes from its packet threads; the activity reads a snapshot.
 */
object PacketLog {
    private const val MAX_LINES = 300
    private val lines = ArrayDeque<String>()
    @Volatile var listener: (() -> Unit)? = null

    fun add(line: String) {
        synchronized(lines) {
            lines.addLast(line)
            while (lines.size > MAX_LINES) lines.removeFirst()
        }
        listener?.invoke()
    }

    fun snapshot(): String = synchronized(lines) { lines.joinToString("\n") }

    fun clear() {
        synchronized(lines) { lines.clear() }
    }
}
