//! E-mail files (.eml): subject, sender, recipients, date, the attachments and the message text
//! (the plain part, or text taken from the HTML part).

use gpui::*;
use rf_ui::selection::SelectableText;
use rf_ui::tokens::{space, typography};
use rf_ui::{h_flex, v_flex};

use crate::look::viewer::{Loaded, Prepared, Probe, Viewer};
use crate::t;

const READ_MAX: u64 = 32 << 20;

#[derive(Default)]
pub struct EmailViewer {
    mail: Option<Mail>,
    paragraphs: Vec<std::sync::Arc<rf_ui::text::Rich>>,
    error: Option<String>,
    loaded: Option<LoadedEmail>,
}

enum EmailLoadError {
    Io(String),
    Unreadable,
}

struct LoadedEmail {
    result: Result<(Mail, Vec<std::sync::Arc<rf_ui::text::Rich>>), EmailLoadError>,
}

fn load_email(path: &std::path::Path) -> LoadedEmail {
    use std::io::Read;
    let mut buf = Vec::new();
    let result = match std::fs::File::open(path).and_then(|file| file.take(READ_MAX).read_to_end(&mut buf)) {
        Ok(_) => match parse(&buf) {
            Some(m) => {
                // Keep the existing limit on custom wrapping for very large messages.
                let paragraphs = if m.body.len() <= 2 << 20 && crate::rtl::has_rtl(&m.body) {
                    rf_ui::text::mail_paragraphs(&m.body)
                } else {
                    Vec::new()
                };
                Ok((m, paragraphs))
            }
            None => Err(EmailLoadError::Unreadable),
        },
        Err(e) => Err(EmailLoadError::Io(e.to_string())),
    };
    LoadedEmail { result }
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Mail {
    pub subject: SharedString,
    pub from: SharedString,
    pub to: SharedString,
    pub cc: SharedString,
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

/// Text that does not say which encoding it is in, where it is clearly no UTF-8: mails from old programs, in the code page of their
/// PC. (A UTF-8 text with a few broken letters in it stays one.)
fn old_text(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).is_err().then(|| String::from_utf8_lossy(bytes))?;
    let broken = text.chars().filter(|c| *c == char::REPLACEMENT_CHARACTER).count();
    let letters = text.chars().filter(|c| !c.is_ascii()).count() - broken;
    (broken > letters).then(|| rf_core::textload::detect_and_decode(bytes).0)
}

/// The text of a part, in the encoding it names, else as [`old_text`] reads it.
fn part_text<'a>(p: &mail_parser::MessagePart<'a>) -> Option<std::borrow::Cow<'a, str>> {
    let (text, problems) = p.text_checked()?;
    let named = p.content_type().is_some_and(|c| c.has_attribute("charset")) && !problems.contains(mail_parser::DecodeProblems::UNKNOWN_CHARSET);
    if !named && let Some(old) = old_text(&p.decoded()) {
        return Some(old.into());
    }
    Some(text)
}

pub(crate) fn parse(bytes: &[u8]) -> Option<Mail> {
    // The subject and the names can be in an old code page too, written as they are.
    let head_end = (0..bytes.len()).find(|&i| bytes[i..].starts_with(b"\n\n") || bytes[i..].starts_with(b"\n\r\n")).unwrap_or(bytes.len());
    let (head, rest) = bytes.split_at(head_end);
    let with_head = old_text(head).map(|head| [head.as_bytes(), rest].concat());
    let m = mail_parser::MessageParser::default().parse(with_head.as_deref().unwrap_or(bytes))?;
    let date = m.date().map(|d| {
        let ms = d.to_timestamp() * 1000;
        rf_core::format::datetime_full(ms)
    });
    // Some programs send an empty plain text beside the HTML one: the message is only in the HTML then.
    let all_in_html = m.text_body().all(|p| p.in_html_body() || p.text().is_some_and(|t| t.trim().is_empty()));
    let parts: Vec<_> = if all_in_html { m.html_body().collect() } else { m.text_body().collect() };
    // (a picture in the middle of a plain mail splits its text into parts, and they are all the message)
    let body = parts
        .iter()
        .filter_map(|p| match p.kind() {
            mail_parser::PartKind::Text => part_text(p),
            mail_parser::PartKind::Html => part_text(p).map(|html| mail_parser::decoders::html::html_to_text(&html).into()),
            _ => None,
        })
        .map(|b| b.trim().to_string())
        .filter(|b| !b.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    Some(Mail {
        subject: m.subject().unwrap_or_default().into(),
        from: addresses(m.from()).into(),
        to: addresses(m.to()).into(),
        cc: addresses(m.cc()).into(),
        date: date.unwrap_or_default().into(),
        body: body.into(),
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
    fn loader(&self) -> Option<fn(&Probe) -> Loaded> {
        Some(|f| Box::new(load_email(&f.path)))
    }
    fn take_loaded(&mut self, loaded: Loaded) {
        self.loaded = loaded.downcast::<LoadedEmail>().ok().map(|l| *l);
    }
    fn prepare(&mut self, f: &Probe, _cx: &mut App) -> Prepared {
        self.mail = None;
        self.paragraphs.clear();
        self.error = None;
        let loaded = self.loaded.take().unwrap_or_else(|| load_email(&f.path));
        match loaded.result {
            Ok((m, paragraphs)) => {
                self.paragraphs = paragraphs;
                self.mail = Some(m);
            }
            Err(EmailLoadError::Unreadable) => self.error = Some(t!("E-posta okunamadı").to_string()),
            Err(EmailLoadError::Io(e)) => self.error = Some(e),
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
        if !m.cc.is_empty() {
            head = head.child(field("dl-email-cc", t!("Bilgi (Cc)"), &m.cc));
        }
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
        self.loaded = None;
    }
}

#[cfg(test)]
mod tests {
    use super::{EmailLoadError, EmailViewer, Probe, Viewer};

    fn probe(path: std::path::PathBuf) -> Probe {
        Probe { ext: Probe::ext_of(&path), path, head: Vec::new(), is_dir: false, exists: true }
    }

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
Cc: =?UTF-8?Q?Ay=C5=9Fe?= <ayse@example.com>, can@example.com\r\n\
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
        assert_eq!(m.cc, "Ayşe <ayse@example.com>, can@example.com");
        assert!(m.body.starts_with("Merhaba, ekte rapor var."));
        assert_eq!(m.attachments, vec![("rapor.pdf".to_string(), 9)]);
        assert!(!m.date.is_empty());
    }

    /// A picture put in the middle of a plain mail (as Apple Mail sends it) splits the text into two parts.
    #[test]
    fn the_text_after_a_picture_in_the_mail_is_shown_too() {
        let raw = "From: Ali <ali@example.com>\r\n\
Subject: Photo\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"b1\"\r\n\
\r\n\
--b1\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
Here is the photo.\r\n\
--b1\r\n\
Content-Type: image/jpeg; name=\"a.jpg\"\r\n\
Content-Disposition: inline; filename=\"a.jpg\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
/9j/4AAQ\r\n\
--b1\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
The meeting moved to Friday.\r\n\
--b1--\r\n";
        let m = super::parse(raw.as_bytes()).expect("parses");
        assert_eq!(&*m.body, "Here is the photo.\n\nThe meeting moved to Friday.");
        // the plain and the HTML form of one text are one message, not two
        let both = "Content-Type: multipart/alternative; boundary=\"b1\"\r\n\r\n--b1\r\nContent-Type: text/plain\r\n\r\nHello\r\n\
--b1\r\nContent-Type: text/html\r\n\r\n<p>Hello</p>\r\n--b1--\r\n";
        assert_eq!(&*super::parse(both.as_bytes()).expect("parses").body, "Hello");
    }

    /// Mails from China, Japan, Taiwan and Korea are often in the encodings used there before UTF-8.
    #[test]
    fn mails_in_east_asian_encodings_are_readable() {
        let mails: [(&str, &str, &[u8], &str); 6] = [
            ("iso-2022-jp", "GyRCJTMlcyVLJUElTxsoQg==", b"\x1b$B%3%s%K%A%O\x1b(B", "コンニチハ"),
            ("Shift_JIS", "g1KDk4Nqg2CDbg==", b"\x83\x52\x83\x93\x83\x6a\x83\x60\x83\x6e", "コンニチハ"),
            ("gb2312", "xOO6ww==", b"\xc4\xe3\xba\xc3", "你好"),
            ("gb18030", "xOO6ww==", b"\xc4\xe3\xba\xc3", "你好"),
            ("big5", "p0Gmbg==", b"\xa7\x41\xa6\x6e", "你好"),
            ("euc-kr", "vsiz5w==", b"\xbe\xc8\xb3\xe7", "안녕"),
        ];
        for (charset, subject, body, text) in mails {
            let head = format!("From: a@example.com\r\nSubject: =?{charset}?B?{subject}?=\r\nContent-Type: text/plain; charset={charset}\r\n\r\n");
            let m = super::parse(&[head.as_bytes(), body].concat()).expect("parses");
            assert_eq!((&*m.subject, &*m.body), (text, text), "{charset}");
        }
    }

    #[test]
    fn loader_populates_mail_and_rtl_paragraphs_and_cleanup_clears_it() {
        let path = std::env::temp_dir().join(format!("rf-email-load-{}.eml", std::process::id()));
        let raw = "From: Ali <ali@example.com>\r\n\
To: Sara <sara@example.com>\r\n\
Subject: RTL test\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
مرحبا بالعالم\r\n\r\nSecond paragraph.\r\n";
        std::fs::write(&path, raw.as_bytes()).expect("write temp eml");

        let mut viewer = EmailViewer::default();
        let loader = viewer.loader().expect("email viewer has a loader");
        viewer.take_loaded(loader(&probe(path.clone())));
        let _ = std::fs::remove_file(&path);

        let (mail, paragraphs) = viewer.loaded.as_ref().and_then(|l| l.result.as_ref().ok()).expect("email loaded");
        assert_eq!(&*mail.subject, "RTL test");
        assert_eq!(paragraphs.len(), 2);

        viewer.cleanup();
        assert!(viewer.loaded.is_none());
    }

    /// Newsletters and some mail programs send a plain text with nothing in it beside the HTML one.
    #[test]
    fn a_mail_with_an_empty_plain_text_shows_its_html_text() {
        let alternative = "--a\r\nContent-Type: text/plain\r\n\r\n \r\n\r\n--a\r\nContent-Type: text/html\r\n\r\n<p>Your order is on its way.</p>\r\n--a--\r\n";
        let raw = format!("Subject: Order\r\nContent-Type: multipart/alternative; boundary=\"a\"\r\n\r\n{alternative}");
        assert_eq!(&*super::parse(raw.as_bytes()).expect("parses").body, "Your order is on its way.");
        // the line a mailing list adds below is not the whole message
        let raw = format!(
            "Subject: Order\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: multipart/alternative; boundary=\"a\"\r\n\r\n{alternative}\
\r\n--b\r\nContent-Type: text/plain\r\n\r\nSent to the list\r\n--b--\r\n"
        );
        assert_eq!(&*super::parse(raw.as_bytes()).expect("parses").body, "Your order is on its way.\n\nSent to the list");
    }

    #[test]
    fn loader_reports_io_and_unreadable_errors() {
        let mut viewer = EmailViewer::default();
        let loader = viewer.loader().expect("email viewer has a loader");

        let missing = std::env::temp_dir().join(format!("rf-email-missing-{}.eml", std::process::id()));
        viewer.take_loaded(loader(&probe(missing)));
        assert!(matches!(viewer.loaded.as_ref().map(|l| &l.result), Some(Err(EmailLoadError::Io(_)))));

        let bad = std::env::temp_dir().join(format!("rf-email-bad-{}.eml", std::process::id()));
        std::fs::write(&bad, b"not an email at all").expect("write temp bad eml");
        viewer.take_loaded(loader(&probe(bad.clone())));
        let _ = std::fs::remove_file(&bad);
        assert!(matches!(viewer.loaded.as_ref().map(|l| &l.result), Some(Err(EmailLoadError::Unreadable))));

        viewer.cleanup();
        assert!(viewer.loaded.is_none());
    }

    /// Old mail programs wrote the letters of their code page as they are, without saying which one it is.
    #[test]
    fn mails_that_do_not_name_their_encoding_are_readable() {
        let mails: [(&[u8], &[u8], &str, &str); 4] = [
            (b"Toplant\xfd saati de\xf0i\xfeti", b"Merhaba Ay\xfee, toplant\xfd saati de\xf0i\xfeti, yar\xfdn g\xf6r\xfc\xfe\xfcr\xfcz.", "Toplantı saati değişti", "Merhaba Ayşe, toplantı saati değişti, yarın görüşürüz."),
            (b"\xc2\xf1\xf2\xf0\xe5\xf7\xe0 \xe7\xe0\xe2\xf2\xf0\xe0", b"\xc7\xe4\xf0\xe0\xe2\xf1\xf2\xe2\xf3\xe9\xf2\xe5, \xc0\xed\xed\xe0! \xc2\xf1\xf2\xf0\xe5\xf7\xe0 \xef\xe5\xf0\xe5\xed\xee\xf1\xe8\xf2\xf1\xff \xed\xe0 \xe7\xe0\xe2\xf2\xf0\xe0.", "Встреча завтра", "Здравствуйте, Анна! Встреча переносится на завтра."),
            (b"Besprechung f\xfcr M\xfcller", b"Hallo J\xfcrgen, die Besprechung f\xe4llt aus. Sch\xf6ne Gr\xfc\xdfe", "Besprechung für Müller", "Hallo Jürgen, die Besprechung fällt aus. Schöne Grüße"),
            (b"\xbb\xe1\xd2\xe9\xca\xb1\xbc\xe4", b"\xc4\xe3\xba\xc3\xa3\xac\xbb\xe1\xd2\xe9\xb8\xc4\xb5\xbd\xc3\xf7\xcc\xec\xcf\xc2\xce\xe7\xc8\xfd\xb5\xe3\xa3\xac\xc7\xeb\xd7\xbc\xca\xb1\xb2\xce\xbc\xd3\xa1\xa3", "会议时间", "你好，会议改到明天下午三点，请准时参加。"),
        ];
        for (raw_subject, raw_body, subject, body) in mails {
            let mail = |kind: &[u8]| [b"From: ", raw_subject, b" <a@example.com>\r\nSubject: ", raw_subject, b"\r\n", kind, b"\r\n", raw_body, b"\r\n"].concat();
            for kind in ["", "Content-Type: text/plain\r\n", "Content-Type: text/html\r\n", "Content-Type: text/plain; charset=x-unknown\r\n"] {
                let m = super::parse(&mail(kind.as_bytes())).expect("parses");
                assert_eq!((&*m.subject, &*m.body), (subject, body), "{kind}");
                assert_eq!(m.from, format!("{subject} <a@example.com>"));
            }
        }
        // one that names its encoding is read in that, and a broken letter does not turn a UTF-8 mail into another encoding
        let named = super::parse(b"Subject: x\r\nContent-Type: text/plain; charset=iso-8859-1\r\n\r\n\xfe\xfd").expect("parses");
        assert_eq!(&*named.body, "þý");
        let broken = super::parse(&["Subject: çay\r\n\r\nşeker, süt ve ".as_bytes(), b"\xc3"].concat()).expect("parses");
        assert_eq!((&*broken.subject, &*broken.body), ("çay", "şeker, süt ve \u{fffd}"));
    }
}
