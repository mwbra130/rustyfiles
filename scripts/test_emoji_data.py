"""Run with python -B scripts/test_emoji_data.py. No downloads needed."""

import unittest

import emoji_data as data


class EmojiDataTest(unittest.TestCase):
    def test_only_fully_qualified_in_source_order(self):
        version, rows = data.parse_list("""# Version: 18.0
# group: Smileys & Emotion
# subgroup: face-smiling
1F600 ; fully-qualified # face
# subgroup: heart
2764 ; unqualified # heart
2764 FE0F ; fully-qualified # heart
# group: People & Body
# subgroup: person
1F469 200D 2695 ; minimally-qualified # doctor
1F469 200D 2695 FE0F ; fully-qualified # doctor
# group: Component
# subgroup: skin-tone
1F3FB ; component # light skin tone""".splitlines())
        self.assertEqual(version, "18.0")
        self.assertEqual(list(rows), ["😀", "❤", "👩‍⚕"])
        self.assertEqual(data.list_body(rows).decode(), "😀\t0\t0\n❤️\t0\t1\n👩‍⚕️\t1\t0\n")

    def test_ambiguous_selector_key_is_rejected(self):
        with self.assertRaisesRegex(ValueError, "duplicate"):
            data.parse_list(["# Version: 18.0", "# group: Smileys & Emotion", "# subgroup: heart",
                             "2764 FE0F ; fully-qualified", "2764 ; fully-qualified"])

    def test_inherit_name_and_keywords_separately(self):
        own = {"❤": ("", ["amor"]), "😀": ("sorriso", [])}
        parent = {"❤": ("coração", ["vermelho"]), "😀": ("cara", ["feliz"])}
        self.assertEqual(data.resolve("❤", [own, parent]), ("coração", ["amor"]))
        self.assertEqual(data.resolve("😀", [own, parent]), ("sorriso", ["feliz"]))
        self.assertEqual(data.terms(["↑↑↑", "∅∅∅", " ", " face "]), ["face"])
        for delimiter in "\t\r\n":
            with self.assertRaises(ValueError):
                data.terms(["a" + delimiter + "b"])

    def test_omit_duplicate_terms_and_inherit_english(self):
        en = ("red heart", ["heart", "love"])
        self.assertEqual(data.text_row("", [], en), "\n")
        self.assertEqual(data.text_row("red heart", ["heart", "like"], en), "\tlike\n")
        words = ["kalp", "kırmızı kalp", "Love", "kalp", "aşk"]
        self.assertEqual(data.text_row("kırmızı kalp", words, en), "kırmızı kalp\tkalp\taşk\n")

    def test_locale_parents(self):
        for tag, expected in {
            "pt-BR": ["pt"], "pt-PT": ["pt-PT", "pt"], "es-419": ["es-419", "es"],
            "de-DE": ["de"], "nb-NO": ["no"], "sr-Cyrl": ["sr"], "en-GB": ["en-GB"],
            "zh-Hans": ["zh"], "zh-Hant": ["zh-Hant"],
        }.items():
            self.assertEqual(data.sources(tag), expected)


if __name__ == "__main__":
    unittest.main()
