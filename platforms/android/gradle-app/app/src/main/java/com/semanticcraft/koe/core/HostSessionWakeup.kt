package com.semanticcraft.koe.core

fun HostSessionStore.setWakeupCallback(onWakeup: (() -> Unit)?): Boolean =
    synchronized(stateLock) {
        registeredWakeupCallback = onWakeup
        if (handle == 0L) false else bridge.sessionSetWakeupCallback(handle, onWakeup)
    }

fun HostSessionStore.nextTimerDelayMs(nowEpochSec: Long = 0L): Long =
    synchronized(stateLock) {
        if (handle == 0L) -1L else bridge.sessionNextTimerDelayMs(handle, resolveNowEpochSec(nowEpochSec))
    }
