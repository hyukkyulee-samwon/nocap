package com.nocap.mobile

import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import com.nocap.mobile.core.ApprovalOption
import com.nocap.mobile.ui.ChatCustomLink
import com.nocap.mobile.ui.InlineStyles
import com.nocap.mobile.ui.Markdown
import com.nocap.mobile.ui.appendInline
import com.nocap.mobile.ui.displayLabel
import com.nocap.mobile.ui.parseChatCustomLink
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class MarkdownLinksTest {
    @Test fun parsesSidecarConversationAndFileCustomLinks() {
        val swarmUrl = "sidecar://swarm/swarm_board/?auto_open=false"
        assertEquals(ChatCustomLink.Swarm(swarmUrl), parseChatCustomLink(swarmUrl))
        assertEquals(ChatCustomLink.Swarm(swarmUrl), parseChatCustomLink("  $swarmUrl  "))

        assertEquals(
            ChatCustomLink.Conversation(id = "abc-123", url = "conversation://abc-123"),
            parseChatCustomLink("conversation://abc-123"),
        )
        assertEquals(
            ChatCustomLink.Conversation(id = "abc-123", url = "conversation://abc-123/"),
            parseChatCustomLink("conversation://abc-123/"),
        )

        assertEquals(
            ChatCustomLink.File(path = "/tmp/foo.kt", url = "file:///tmp/foo.kt"),
            parseChatCustomLink("file:///tmp/foo.kt"),
        )
        assertEquals(
            ChatCustomLink.File(path = "/tmp/Release Notes+v1.kt", url = "file:///tmp/Release%20Notes+v1.kt#L12-L20"),
            parseChatCustomLink("file:///tmp/Release%20Notes+v1.kt#L12-L20"),
        )
        assertEquals(
            ChatCustomLink.File(path = "/Users/example/샘플 폴더/a.kt", url = "file:///Users/example/%EC%83%98%ED%94%8C%20%ED%8F%B4%EB%8D%94/a.kt"),
            parseChatCustomLink("file:///Users/example/%EC%83%98%ED%94%8C%20%ED%8F%B4%EB%8D%94/a.kt"),
        )
    }

    @Test fun rejectsUnsafeOrUnsupportedSchemes() {
        for (url in listOf(
            "javascript:alert(1)",
            "JAVASCRIPT:void(0)",
            "intent://scan/#Intent;scheme=zxing;end",
            "data:text/html,<script>alert(1)</script>",
            "https://example.com",
            "sidecar://",
            "conversation://",
            "file://",
            "sidecar://swarm\nnewline",
            "",
        )) {
            assertNull(url, parseChatCustomLink(url))
        }
    }

    @Test fun appendInlineAttachesClickableCustomLinksOnlyWhenHandlerProvided() {
        val pill = SpanStyle(color = Color.Blue, fontWeight = FontWeight.SemiBold, background = Color.LightGray)
        val styles = InlineStyles(SpanStyle(), SpanStyle(color = Color.Blue), null, swarmPill = pill)
        val nodes = Markdown.inline(
            "[Open the Swarm UI](sidecar://swarm/swarm_board/?auto_open=false) · " +
                "[Prev](conversation://abc-123) · [foo.kt](file:///tmp/foo.kt) · [bad](javascript:alert(1))",
        )

        // Without a handler, custom links remain plain text (preserving existing test contracts).
        val plain = buildAnnotatedString { appendInline(nodes, styles) }
        assertTrue(plain.getLinkAnnotations(0, plain.length).isEmpty())

        // With a handler, custom links become Clickable annotations and invoke the handler with parsed values.
        val clicked = mutableListOf<ChatCustomLink>()
        val interactive = buildAnnotatedString { appendInline(nodes, styles) { clicked += it } }
        val links = interactive.getLinkAnnotations(0, interactive.length)
        assertEquals(3, links.size)

        val swarmLink = links[0].item as LinkAnnotation.Clickable
        assertEquals("sidecar://swarm/swarm_board/?auto_open=false", swarmLink.tag)
        assertEquals(pill, swarmLink.styles?.style)
        swarmLink.linkInteractionListener?.onClick(swarmLink)

        val convLink = links[1].item as LinkAnnotation.Clickable
        convLink.linkInteractionListener?.onClick(convLink)

        val fileLink = links[2].item as LinkAnnotation.Clickable
        fileLink.linkInteractionListener?.onClick(fileLink)

        assertEquals(
            listOf(
                ChatCustomLink.Swarm("sidecar://swarm/swarm_board/?auto_open=false"),
                ChatCustomLink.Conversation("abc-123", "conversation://abc-123"),
                ChatCustomLink.File("/tmp/foo.kt", "file:///tmp/foo.kt"),
            ),
            clicked,
        )
    }

    @Test fun localizesAcceptExecpolicyLabelForKoreanOnly() {
        val execPolicy = ApprovalOption(id = "accept_execpolicy", label = "Always allow similar", style = "secondary")
        val other = ApprovalOption(id = "custom_action", label = "Custom", style = "secondary")
        assertEquals("유사 명령 항상 허용", execPolicy.displayLabel(korean = true))
        assertEquals("Always allow similar", execPolicy.displayLabel(korean = false))
        assertEquals("Custom", other.displayLabel(korean = true))
        assertEquals("Custom", other.displayLabel(korean = false))
    }
}
