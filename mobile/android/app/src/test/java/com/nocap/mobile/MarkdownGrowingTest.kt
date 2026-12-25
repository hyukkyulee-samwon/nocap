package com.nocap.mobile

import com.nocap.mobile.ui.Markdown
import com.nocap.mobile.ui.MdBlock
import com.nocap.mobile.ui.MdInline
import kotlin.random.Random
import org.junit.Assert.assertEquals
import org.junit.Assert.assertSame
import org.junit.Test

/** [Markdown.Growing] skips the settled start of a streaming reply, and must still read exactly what [Markdown.parse] reads. */
class MarkdownGrowingTest {
    private fun paragraph(text: String) = MdBlock.Paragraph(listOf(MdInline.Text(text)))

    @Test fun aHeadingThatTurnsOutToBeProseJoinsTheParagraphAbove() {
        val reader = Markdown.Growing()
        reader.parse("alpha\n# Heading\nbeta\ngamma")
        assertEquals(listOf(paragraph("alpha\nbeta\ngamma")), reader.parse("alpha\nbeta\ngamma"))
    }

    @Test fun anythingThatEndedASettledBlockCanBeRewritten() {
        val rewrites = listOf(
            // The list goes on across the blank line once an item follows it.
            "- a\n\nprose\nmore\nend" to "- a\n\n- b\nmore\nend",
            "> a\nprose\nmore\nend" to "> a\n> prose\nmore\nend",
            "a | b\n--|--\n1 | 2\nprose\nmore\nend" to "a | b\n--|--\n1 | 2\n3 | 4\nmore\nend",
            // The delimiter row is what makes the line above it a table instead of prose.
            "alpha\na | b\n--|--\n1 | 2\nend" to "alpha\na | b\nbeta\n1 | 2\nend",
            "alpha\n\nbeta\ngamma\nend" to "alpha\nbeta\ngamma\nend",
            "```\ncode\n```\nprose\nmore\nend" to "```\ncode\nprose\n```\nmore\nend",
            "alpha\n# Heading\nbeta\ngamma" to "alpha\n",
            "alpha\n# Heading\nbeta\ngamma" to "alpha\r\n# Heading\r\nbeta",
        )
        for ((before, after) in rewrites) {
            val reader = Markdown.Growing()
            reader.parse(before)
            assertEquals(after, Markdown.parse(after), reader.parse(after))
            assertEquals(before, Markdown.parse(before), reader.parse(before))
        }
    }

    @Test fun blocksThatMoreTextCannotChangeKeepTheirInstance() {
        val reader = Markdown.Growing()
        val first = reader.parse("alpha\n# Heading\nbeta\ngamma")
        val next = reader.parse("alpha\n# Heading\nbeta\ngamma\ndelta")
        assertSame(first[0], next[0])
        assertEquals(Markdown.parse("alpha\n# Heading\nbeta\ngamma\ndelta"), next)
        // Text rewritten further down leaves the settled start alone.
        assertSame(first[0], reader.parse("alpha\n# Heading\nbeta\ngamma\nepsilon")[0])
    }

    @Test fun streamedCutAndEditedTextsAlwaysReadLikeAFreshParse() {
        val lines = listOf(
            "alpha", "beta **bold**", "", "", "# Heading", "- item", "  - nested", "1. one", "2. two", "> quote", "---",
            "a | b", "--|--", "1 | 2", "```kotlin", "```", "~~~", "   ", "    indented", "tail\\",
        )
        val random = Random(20261225)
        repeat(400) {
            val reader = Markdown.Growing()
            var text = ""
            repeat(30) {
                text = when (random.nextInt(10)) {
                    0 -> text.take(random.nextInt(text.length + 1))
                    1, 2 -> text.split('\n').toMutableList().also { it[random.nextInt(it.size)] = lines.random(random) }.joinToString("\n")
                    3 -> text + lines.random(random).take(3)
                    else -> text + lines.random(random) + "\n"
                }
                assertEquals(text, Markdown.parse(text), reader.parse(text))
            }
        }
    }
}
