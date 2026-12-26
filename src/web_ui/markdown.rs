//! Project Markdown into inert HTML for browser replies.
use pulldown_cmark::{Alignment, Event, HeadingLevel, Options, Parser, Tag, TagEnd, html};

pub(super) fn render(text: &str) -> String {
    let mut links = Vec::new();
    let events = Parser::new_ext(text, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH)
        .filter_map(|event| match event {
            // The HTML writer escapes text. Model output never supplies its own tags.
            Event::Html(text) | Event::InlineHtml(text) => Some(Event::Text(text)),
            Event::Start(Tag::Image { .. }) | Event::End(TagEnd::Image) => None,
            Event::Start(Tag::Link { ref dest_url, .. }) => {
                let allowed = dest_url.parse::<ureq::http::Uri>().is_ok_and(|uri| {
                    matches!(uri.scheme_str(), Some("http" | "https")) && uri.host().is_some()
                });
                links.push(allowed);
                allowed.then_some(event)
            }
            Event::End(TagEnd::Link) => links.pop().unwrap_or_default().then_some(event),
            // The writer uses inline styles for alignment, which the browser CSP blocks.
            Event::Start(Tag::Table(alignments)) => Some(Event::Start(Tag::Table(vec![
                    Alignment::None;
                    alignments.len()
                ]))),
            // Reply headings sit under the conversation's main heading.
            Event::Start(Tag::Heading { level, .. }) => Some(Event::Start(Tag::Heading {
                level: nested_heading(level),
                id: None,
                classes: vec![],
                attrs: vec![],
            })),
            Event::End(TagEnd::Heading(level)) => {
                Some(Event::End(TagEnd::Heading(nested_heading(level))))
            }
            _ => Some(event),
        });
    let mut out = String::new();
    html::push_html(&mut out, events);
    out
}

fn nested_heading(level: HeadingLevel) -> HeadingLevel {
    match level {
        HeadingLevel::H1 => HeadingLevel::H2,
        HeadingLevel::H2 => HeadingLevel::H3,
        HeadingLevel::H3 => HeadingLevel::H4,
        HeadingLevel::H4 => HeadingLevel::H5,
        HeadingLevel::H5 | HeadingLevel::H6 => HeadingLevel::H6,
    }
}

#[cfg(test)]
mod tests {
    use super::render;

    #[test]
    fn renders_formatting_without_active_html_or_embeds() {
        let result = render(concat!(
            "# Report\n\n",
            "| Name | Value |\n| --- | ---: |\n| Sample | 3 |\n\n",
            "`inline` and **bold**\n\n",
            "```sh\nprintf '<test>'\n```\n\n",
            "<div>Raw HTML</div>\n\n",
            "A <b>literal</b> tag.\n\n",
            "![Picture description](https://example.com/test.png)\n\n",
            "[Local file](file:///tmp/test.txt) and [Reference](https://example.com/docs)\n",
        ));
        for expected in [
            "<h2>Report</h2>",
            "<table>",
            "<td>Sample</td>",
            "<code>inline</code>",
            "<strong>bold</strong>",
            "<pre><code class=\"language-sh\">printf '&lt;test&gt;'",
            "&lt;div&gt;Raw HTML&lt;/div&gt;",
            "&lt;b&gt;literal&lt;/b&gt;",
            "<p>Picture description</p>",
            "<p>Local file and <a href=\"https://example.com/docs\">Reference</a></p>",
        ] {
            assert!(
                result.contains(expected),
                "missing {expected:?} in {result}"
            );
        }
        for absent in ["<img", "style=", "href=\"file:"] {
            assert!(
                !result.contains(absent),
                "unexpected {absent:?} in {result}"
            );
        }
    }
}
