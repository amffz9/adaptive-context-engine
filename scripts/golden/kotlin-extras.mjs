// TEMPORARY (Rust port, deleted at cutover). Kotlin sources for the goldens beyond tests/fixtures:
// the fixture file with LF line endings (a Windows checkout has CRLF, which would make the golden
// differ by platform), then constructs the oracle's Kotlin branches handle or skip. Parsed once
// through the recording hook by fixtures.mjs.
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const fixture = fileURLToPath(
  new URL("../../tests/fixtures/kotlin-project/com/example/Widget.kt", import.meta.url)
);

export const kotlinExtras = [
  ["kt", readFileSync(fixture, "utf8").replace(/\r\n/g, "\n")],

  // Class kinds: data, sealed, abstract, open, inner, annotation, value, nested, generic.
  [
    "kt",
    `package demo

/** Holds a pair. */
data class Pair<A, B>(val first: A, val second: B) {
    fun swap(): Pair<B, A> = Pair(second, first)
}

sealed class Shape {
    abstract fun area(): Double
    class Circle(val r: Double) : Shape() {
        override fun area(): Double = Math.PI * r * r
    }
    object Empty : Shape() {
        override fun area() = 0.0
    }
}

abstract class Base<T : Comparable<T>> {
    abstract val id: T
    protected open var label: String = "x"
    inner class Node(val v: Int)
    companion object Factory {
        fun make(): Int = 1
        const val NAME = "base"
    }
}

annotation class Marker(val value: String = "")
fun interface Handler { fun handle(x: Int): Boolean }
value class Meters(val m: Double)
`,
  ],

  // Top-level declarations: functions, extension functions, properties, const, typealias,
  // destructuring, delegated and late-init properties.
  [
    "kt",
    `package demo.util

import kotlin.collections.List as KList
import java.util.*
import kotlin.io.println

const val VERSION = "1.0"
val ANSWER: Int = 42
var counter = 0
lateinit var cache: Map<String, Int>
val lazyValue by lazy { compute() }
val (a, b) = Pair(1, 2)

typealias Handler = (String) -> Unit

fun compute(): Int = 1 + 2

fun String.shout(): String = this.uppercase() + "!"

private fun <T> List<T>.firstOrDefault(default: T): T {
    return if (isEmpty()) default else this[0]
}

suspend fun load(url: String): String {
    val client = Client(url)
    return client.fetch().also { println(it) }
}

fun main(args: Array<String>) {
    val xs = listOf(1, 2, 3)
    xs.map { it * 2 }.forEach { println(it) }
    println("Result: \${compute()} \$ANSWER")
}
`,
  ],

  // Enum classes with constructor arguments, entry bodies and members; interfaces with defaults.
  [
    "kt",
    `package demo

enum class Planet(val mass: Double, val radius: Double) {
    MERCURY(3.303e+23, 2.4397e6),
    EARTH(5.976e+24, 6.37814e6) {
        override fun describe() = "home"
    };

    open fun describe(): String = name
    val gravity: Double get() = mass / (radius * radius)
}

enum class Flag { ON, OFF }

interface Repository<T> {
    val items: List<T>
    fun find(id: Int): T?
    fun save(item: T) {
        println(item)
    }
    companion object {
        val EMPTY = 0
    }
}

class Impl : Repository<String> {
    override val items: List<String> = emptyList()
    override fun find(id: Int): String? = null
    init { println("init") }
    constructor(x: Int) : this()
    constructor(x: Int, y: Int) : this(x)
}
`,
  ],

  // Kotlin script, with annotations, KDoc and trailing comments, and member calls.
  [
    "kts",
    `// build script
import org.gradle.api.Plugin
import org.gradle.api.Project as GradleProject

/**
 * Configures the build.
 */
class Plug : Plugin<GradleProject> {
    override fun apply(target: GradleProject) {
        target.tasks.register("hello") {
            doLast { println("hi from \${target.name}") }
        }
    }
}

val greeting = "hello" // trailing doc
fun helper(x: Int) = x + 1
`,
  ],

  // CRLF line endings, nested objects and classes, overloaded and generic members.
  [
    "kt",
    "package a.b\r\n\r\nobject Outer {\r\n    class Inner {\r\n        fun go(a: Int): Int = a\r\n        fun go(a: String): String = a\r\n    }\r\n    val shared = Inner()\r\n}\r\n\r\nfun use() = Outer.shared.go(1)\r\n",
  ],

  // Malformed input: tree-sitter error recovery keeps the earlier declarations.
  [
    "kt",
    `package broken

class Fine {
    fun ok() = 1
}

fun broken(
class Next { val x = }
interface Last { fun z() }
`,
  ],

  // Empty and tiny files.
  ["kt", ""],
  ["kt", "package only\n"],
];
