//! E-mail files (.eml): subject, sender, recipients, date, the attachments and the message text
//! (the plain part, or text taken from the HTML part).

use gpui::*;
use rf_ui::selection::SelectableText;
use rf_ui::tokens::{space, typography};
use rf_ui::{h_flex, v_flex};

use crate::look::viewer::{Prepared, Probe, Viewer};
use crate::t;

const READ_MAX: u64 = 32 << 20;

#[derive(Default)]
pub struct EmailViewer {
    mail: Option<Mail>,
    paragraphs: Vec<std::sync::Arc<rf_ui::text::Rich>>,
    error: Option<String>,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Mail {
    pub subject: SharedString,
    pub from: SharedString,
    pub to: SharedString,
    pub date: SharedString,
    pub body: SharedString,
    /// (name, size in bytes)
    pub attachments: Vec<(String, usize)>,
}

fn addresses(a: Option<mail_parser::AddressList>) -> String {
    let Some(a) = a else { return String::new() };
    a.mailboxes()
        .map(|x| match (x.name(), x.address()) {
            (Some(n), Some(e)) if !n.is_empty() => format!("{n} <{e}>"),
            (_, Some(e)) => e.to_string(),
            (Some(n), None) => n.to_string(),
            _ => String::new(),
        })
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn parse(bytes: &[u8]) -> Option<Mail> {
    let m = mail_parser::MessageParser::default().parse(bytes)?;
    let date = m.date().map(|d| {
        let ms = d.to_timestamp() * 1000;
        rf_core::format::datetime_full(ms)
    });
    Some(Mail {
        subject: m.subject().unwrap_or_default().into(),
        from: addresses(m.from()).into(),
        to: addresses(m.to()).into(),
        date: date.unwrap_or_default().into(),
        body: m.body_text(0).map(|b| SharedString::new(b.trim())).unwrap_or_default(),
        attachments: m.attachments().map(|a| (a.attachment_name().unwrap_or("?").to_string(), a.decoded_len())).collect(),
    })
}

impl Viewer for EmailViewer {
    fn name(&self) -> &'static str {
        "email"
    }
    fn priority(&self) -> i32 {
        -4
    }
    fn can_handle(&self, f: &Probe) -> bool {
        f.is_file() && f.ext == "eml"
    }
    fn prepare(&mut self, f: &Probe, _cx: &mut App) -> Prepared {
        use std::io::Read;
        let mut buf = Vec::new();
        match std::fs::File::open(&f.path).and_then(|file| file.take(READ_MAX).read_to_end(&mut buf)) {
            Ok(_) => match parse(&buf) {
                Some(m) => {
                    // Keep the existing limit on custom wrapping for very large messages.
                    self.paragraphs = if m.body.len() <= 2 << 20 && crate::rtl::has_rtl(&m.body) {
                        rf_ui::text::mail_paragraphs(&m.body)
                    } else { Vec::new() };
                    self.mail = Some(m);
                }
                None => self.error = Some(t!("E-posta okunamadı").to_string()),
            },
            Err(e) => self.error = Some(e.to_string()),
        }
        Prepared::new((860.0, 760.0), super::file_name(&f.path))
    }
    fn render(&mut self, window: &mut Window, cx: &mut App) -> AnyElement {
        let p = crate::theme::Palette::for_window(window);
        let Some(m) = &self.mail else {
            return div().size_full().p_4().text_color(p.danger).child(self.error.clone().unwrap_or_default()).into_any_element();
        };
        // the subject, the addresses and the text can be selected and copied (an address to write to, a line to quote)
        let field = |id: &'static str, label: &'static str, value: &SharedString| {
            typography::BODY.apply(h_flex()).gap(space::MD)
                .child(div().w(px(64.)).flex_shrink_0().text_color(p.text_tertiary).child(label))
                .child(div().min_w_0().text_color(p.text_secondary).child(SelectableText::new(id, value.clone())))
        };
        let mut head = v_flex()
            .gap_1p5()
            .px_6()
            .pt_5()
            .pb_4()
            .border_b_1()
            .border_color(p.divider)
            .child(typography::TITLE.apply(div()).text_color(p.text).child(if m.subject.is_empty() {
                t!("(konu yok)").into_any_element()
            } else {
                SelectableText::new("dl-email-subject", m.subject.clone()).into_any_element()
            }))
            .child(div().h(px(4.)))
            .child(field("dl-email-from", t!("Kimden"), &m.from))
            .child(field("dl-email-to", t!("Kime"), &m.to));
        if !m.date.is_empty() {
            head = head.child(field("dl-email-date", t!("Tarih"), &m.date));
        }
        if !m.attachments.is_empty() {
            let mut chips = h_flex().gap_2().flex_wrap().pt_2();
            for (name, size) in &m.attachments {
                chips = chips.child(
                    h_flex()
                        .gap_2()
                        .px_3()
                        .py_1()
                        .rounded(crate::theme::RADIUS_SM)
                        .bg(p.hover)
                        .text_sm()
                        .child(div().text_color(p.text).child(name.clone()))
                        .child(div().text_color(p.text_tertiary).child(rf_core::format::size(*size as u64))),
                );
            }
            head = head.child(chips);
        }
        v_flex()
            .size_full()
            .bg(p.content_bg)
            .child(head)
            .child(
                div()
                    .id("dl-email-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_6()
                    .py_4()
                    .text_color(p.text)
                    .text_sm()
                    .line_height(px(22.))
                    .whitespace_normal()
                    .child(if self.paragraphs.is_empty() {
                        SelectableText::new("dl-email-text", m.body.clone()).into_any_element()
                    } else {
                        rf_ui::text::mail_body(&self.paragraphs, window, cx)
                    }),
            )
            .into_any_element()
    }
    fn cleanup(&mut self) {
        self.mail = None;
        self.paragraphs.clear();
        self.error = None;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn mixed_direction_mail_keeps_literal_punctuation_and_indentation() {
        let source = "שלום רות,\r\n\r\n# not a heading\r\n- a *b* [c](d)\r\n  indented\r\n\r\nתודה,\r\nדני";
        let paragraphs = rf_ui::text::mail_paragraphs(source);
        assert_eq!(paragraphs.len(), 3);
        assert_eq!(paragraphs.iter().map(|p| p.literal()).collect::<Vec<_>>().join("\n"), source.replace("\r\n", "\n"));
    }

    #[test]
    fn parses_a_multipart_mail_with_an_attachment() {
        let raw = "From: =?UTF-8?Q?=C3=96zer_G=C3=BCzel?= <ozer@example.com>\r\n\
To: Ali <ali@example.com>, veli@example.com\r\n\
Subject: =?UTF-8?B?VGVzdCDDp8O2emfDvA==?=\r\n\
Date: Sun, 08 Nov 2026 10:30:00 +0300\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"b1\"\r\n\
\r\n\
--b1\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
Merhaba, ekte rapor var.\r\n\
--b1\r\n\
Content-Type: application/pdf; name=\"rapor.pdf\"\r\n\
Content-Disposition: attachment; filename=\"rapor.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
JVBERi0xLjQK\r\n\
--b1--\r\n";
        let m = super::parse(raw.as_bytes()).expect("parses");
        assert_eq!(m.subject, "Test çözgü");
        assert_eq!(m.from, "Özer Güzel <ozer@example.com>");
        assert_eq!(m.to, "Ali <ali@example.com>, veli@example.com");
        assert!(m.body.starts_with("Merhaba, ekte rapor var."));
        assert_eq!(m.attachments, vec![("rapor.pdf".to_string(), 9)]);
        assert!(!m.date.is_empty());
    }
}
