import 'package:flutter_test/flutter_test.dart';
import 'package:veylo_flutter/player/subtitle_languages.dart';

bool m(String language, String code, String query) =>
    subtitleLanguageMatches(language: language, code: code, query: query);

void main() {
  test('English names, codes and word starts match', () {
    expect(m('Italian', 'ita', 'Italian'), isTrue);
    expect(m('Italian', 'ita', 'ita'), isTrue);
    expect(m('Portuguese (Brazil)', 'pob', 'brazil'), isTrue);
    expect(m('Portuguese (Brazil)', 'pob', 'POB'), isTrue);
    expect(m('English', 'eng', ''), isTrue);
  });

  test('own and Italian names match, accents or not', () {
    expect(m('Italian', 'ita', 'italiano'), isTrue);
    expect(m('English', 'eng', 'inglese'), isTrue);
    expect(m('French', 'fre', 'Français'), isTrue);
    expect(m('French', 'fre', 'francese'), isTrue);
    expect(m('German', 'ger', 'tedesco'), isTrue);
    expect(m('German', 'ger', 'Deutsch'), isTrue);
    expect(m('Spanish', 'spa', 'español'), isTrue);
    expect(m('Spanish (Latin America)', 'spl', 'latino'), isTrue);
    expect(m('Portuguese (Brazil)', 'pob', 'brasiliano'), isTrue);
    expect(m('Greek', 'ell', 'greco'), isTrue);
  });

  test('other languages do not match', () {
    expect(m('English', 'eng', 'italiano'), isFalse);
    expect(m('Spanish', 'spa', 'portoghese'), isFalse);
    expect(m('Italian', 'ita', 'fr'), isFalse);
  });
}
