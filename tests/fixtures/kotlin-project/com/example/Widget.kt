package com.example

import java.util.List
import kotlin.collections.*
import kotlin.math.PI as Pi

/**
 * A widget in the UI tree.
 */
class Widget(val name: String) : Drawable {
    companion object {
        const val MAX_SIZE = 100
    }

    val size: Int = 5

    constructor() : this("default")

    fun draw() {
        println(name)
    }
}

interface Drawable {
    val defaultSize: Int

    fun draw()

    fun reset() {
        // no-op
    }
}

object Singleton {
    fun ping() {}
}

enum class Color {
    RED, GREEN, BLUE;

    fun isPrimary(): Boolean = true
}
