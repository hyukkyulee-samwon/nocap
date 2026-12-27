package com.nocap.mobile

import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import com.nocap.mobile.ui.InlineStyles
import com.nocap.mobile.ui.Markdown
import com.nocap.mobile.ui.MarkdownImageRules
import com.nocap.mobile.ui.MdBlock
import com.nocap.mobile.ui.MdInline
import com.nocap.mobile.ui.appendInline
import com.nocap.mobile.ui.plainText
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class MarkdownListsAndLinksTest {
    private fun streamed(text: String): List<MdBlock> {
        val reader = Markdown.Growing()
        for (end in 1..text.length) {
            val prefix = text.take(end)
            assertEquals(prefix, Markdown.parse(prefix), reader.parse(prefix))
        }
        return reader.parse(text)
    }

    @Test fun pipesInTheNextBulletDoNotExtendTheTable() {
        val table = "| Task | Result |\n| --- | --- |\n| Build | OK |"
        val blocks = streamed("$table\n- Run `make test || exit 1` before deploying.")
        assertEquals(2, blocks.size)
        assertEquals(listOf("Build", "OK"), (blocks.first() as MdBlock.Table).rows.single().map { it.plainText() })
        val item = (blocks.last() as MdBlock.Items).items.single()
        assertEquals("Run make test || exit 1 before deploying.", item.content.plainText())
        assertEquals(MdInline.Code("make test || exit 1"), item.content[1])
    }

    @Test fun aHeadingOrQuoteWithPipesAlsoEndsTheTable() {
        val blocks = Markdown.parse("A | B\n--- | ---\nx \\| y | z\n| short |\n# One | Two\n> A | B")
        val rows = (blocks.first() as MdBlock.Table).rows
        assertEquals(2, rows.size)
        assertEquals("x | y", rows[0][0].plainText())
        assertEquals("", rows[1][1].plainText())
        assertEquals("One | Two", (blocks[1] as MdBlock.Heading).content.plainText())
        assertTrue(blocks[2] is MdBlock.Quote)
        assertTrue(Markdown.parse("A | B\n--- | ---\n> A | B").last() is MdBlock.Quote)
    }

    @Test fun firstColumnComparisonsKeepTheirGreaterThanSignsUntilAQuote() {
        val table = "Coverage | Result\n--- | ---\n<90% | Retry\n>=90% | Pass\n  >95% | Excellent\n> 200 ms | Slow"
        for (quote in listOf("  > A | B", ">")) {
            val blocks = streamed("$table\n$quote")
            assertEquals(2, blocks.size)
            val rows = (blocks.first() as MdBlock.Table).rows
            assertEquals(listOf(listOf("<90%", "Retry"), listOf(">=90%", "Pass"), listOf(">95%", "Excellent"), listOf("> 200 ms", "Slow")),
                rows.map { row -> row.map { it.plainText() } })
            assertTrue(blocks.last() is MdBlock.Quote)
        }
    }

    @Test fun aFenceOnTheMarkerLineCopiesOnlyTheCommand() {
        val blocks = streamed("1. ```bash\n   echo hello\n   ```\n\n2. Check the result.")
        assertEquals(3, blocks.size)
        val list = blocks.first() as MdBlock.Items
        assertTrue(list.endsWithFence)
        assertEquals("1.", list.items.single().marker)
        assertTrue(list.items.single().content.isEmpty())
        assertEquals(MdBlock.Code("bash", "echo hello"), blocks.filterIsInstance<MdBlock.Code>().single())
        val second = (blocks.last() as MdBlock.Items).items.single()
        assertEquals("2.", second.marker)
        assertEquals("Check the result.", second.content.plainText())
    }

    @Test fun aLaterListFencePreservesExtraIndentationAndRequiresAMatchingClose() {
        val blocks = streamed("- First\n- ~~~~sh\n    echo hello\n  ~~~\n  ```\n  ~~~~\n- Next\n\nTail")
        assertEquals(2, (blocks.first() as MdBlock.Items).items.size)
        assertEquals(MdBlock.Code("sh", "  echo hello\n~~~\n```"), blocks[1])
        assertEquals("Next", (blocks[2] as MdBlock.Items).items.single().content.plainText())
    }

    @Test fun nestedStepsKeepTheirDepthAcrossAFencedSibling() {
        val first = "- Install\n  1. ```sh\n     echo hello\n     ```\n  2. Verify\n- Done"
        val blocks = streamed(first)
        val items = blocks.filterIsInstance<MdBlock.Items>().flatMap { it.items }
        assertEquals(listOf(0, 1, 1, 0), items.map { it.depth })
        assertEquals(listOf(null, "1.", "2.", null), items.map { it.marker })
        assertEquals(MdBlock.Code("sh", "echo hello"), blocks.filterIsInstance<MdBlock.Code>().single())

        val reader = Markdown.Growing()
        reader.parse("$first\n")
        val extended = "$first\n  1. Check again"
        assertEquals(Markdown.parse(extended), reader.parse(extended))
        assertEquals(1, (reader.parse(extended).last() as MdBlock.Items).items.last().depth)
    }

    @Test fun aTaskCheckboxDoesNotConsumeProgramIndentation() {
        for (box in listOf("[ ]", "[x]")) {
            val source = "- $box ```python\n  if ready:\n      run()"
            val expected = MdBlock.Code("python", "if ready:\n    run()")
            assertEquals(expected, streamed(source).last())
            val blocks = streamed("$source\n  ```")
            assertEquals(expected, blocks.last())
            assertEquals(box == "[x]", (blocks.first() as MdBlock.Items).items.single().checked)
        }
    }

    @Test fun taskFenceExamplesAreNeverReplacedWithThumbnails() {
        val image = "![logo](https://example.org/logo.png)"
        for (mark in listOf("~~~", "```")) {
            val source = "- [ ] ${mark}md\n      $image\n      $mark"
            val part = MarkdownImageRules.parts(source, "Image").single()
            assertTrue(part.images.isEmpty())
            assertEquals(source, part.text)
            assertEquals(MdBlock.Code("md", "    $image"), Markdown.parse(part.text).last())
            assertEquals(listOf("logo"), MarkdownImageRules.extractImages("$source\n\n$image").map { it.alt })
        }
    }

    @Test fun bracketedDestinationsKeepSpacesAndOnlyEncodeThemForTheTap() {
        val styles = InlineStyles(SpanStyle(), SpanStyle(), null)
        val address = "https://example.com/Release Notes.pdf"
        for (title in listOf("", " \"Download PDF\"")) {
            val nodes = Markdown.inline("[Release notes](<$address>$title)")
            assertEquals(address, (nodes.single() as MdInline.Link).url)
            val label = buildAnnotatedString { appendInline(nodes, styles) }
            assertEquals("Release notes", label.text)
            val link = label.getLinkAnnotations(0, label.length).single()
            assertEquals(0, link.start)
            assertEquals(label.length, link.end)
            assertEquals("https://example.com/Release%20Notes.pdf", (link.item as LinkAnnotation.Url).url)
        }
        val blocked = buildAnnotatedString { appendInline(Markdown.inline("[local](<file:///Release Notes.pdf>)"), styles) }
        assertEquals("local", blocked.text)
        assertTrue(blocked.getLinkAnnotations(0, blocked.length).isEmpty())
    }

    @Test fun parenthesesInBracketedAddressesDoNotCloseTheLink() {
        val styles = InlineStyles(SpanStyle(), SpanStyle(), null)
        for (name in listOf("1).pdf", "1(%20draft.pdf")) {
            val address = "https://example.org/Release $name"
            for (title in listOf("", " \"Notes )\"", " 'Notes'", " (Notes)")) {
                val nodes = Markdown.inline("[Notes](<$address>$title)")
                assertEquals(address, (nodes.single() as MdInline.Link).url)
                val text = buildAnnotatedString { appendInline(nodes, styles) }
                assertEquals("Notes", text.text)
                val link = text.getLinkAnnotations(0, text.length).single()
                assertEquals("https://example.org/Release%20$name", (link.item as LinkAnnotation.Url).url)
            }
        }
    }

    @Test fun malformedOrStreamingAngleLinksStayLiteralUntilComplete() {
        val styles = InlineStyles(SpanStyle(), SpanStyle(), null)
        fun assertLiteral(source: String) {
            val text = buildAnnotatedString { appendInline(Markdown.inline(source), styles) }
            assertEquals(source, text.text)
            assertTrue(source, text.getLinkAnnotations(0, text.length).isEmpty())
        }
        val start = "[Release notes](<https://example.org/Release Notes.pdf"
        for (tail in listOf(")", ">junk)", "> unexpected)", "> \"unfinished)", "> 'title' more)")) {
            assertLiteral(start + tail)
        }
        assertLiteral("$start> \"unfinished https://example.org/other")
        val complete = "$start> \"Download\")"
        for (end in 1 until complete.length) assertLiteral(complete.take(end))
        val nodes = (streamed(complete).single() as MdBlock.Paragraph).content
        val text = buildAnnotatedString { appendInline(nodes, styles) }
        assertEquals("Release notes", text.text)
        val link = text.getLinkAnnotations(0, text.length).single()
        assertEquals("https://example.org/Release%20Notes.pdf", (link.item as LinkAnnotation.Url).url)
        val after = Markdown.inline("$start) and $complete")
        assertEquals(listOf(MdInline.Text("$start) and ")) + nodes, after)
    }
}
