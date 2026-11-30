/// Every way a viewer may type a subtitle language: its English name (what the backend labels a
/// subtitle with), its own name, and its Italian name, without accents.
const Map<String, List<String>> _aliases = {
  'english': ['inglese', 'anglais', 'englisch', 'ingles'],
  'italian': ['italiano', 'italien', 'italienisch'],
  'spanish': ['espanol', 'castellano', 'spagnolo', 'espagnol', 'spanisch'],
  'french': ['francais', 'francese', 'franzosisch', 'frances'],
  'german': ['deutsch', 'tedesco', 'allemand', 'aleman'],
  'portuguese': ['portugues', 'portoghese', 'brasileiro', 'brasiliano', 'brazilian'],
  'japanese': ['nihongo', 'giapponese', 'japonais'],
  'korean': ['hangugeo', 'coreano', 'coreen'],
  'chinese': ['zhongwen', 'cinese', 'chinois', 'mandarin', 'mandarino'],
  'russian': ['russkiy', 'russo', 'russe', 'ruso'],
  'dutch': ['nederlands', 'olandese', 'neerlandais', 'flemish', 'fiammingo'],
  'polish': ['polski', 'polacco', 'polonais'],
  'swedish': ['svenska', 'svedese', 'suedois'],
  'danish': ['dansk', 'danese', 'danois'],
  'norwegian': ['norsk', 'norvegese', 'norvegien'],
  'finnish': ['suomi', 'finlandese', 'finnois'],
  'turkish': ['turkce', 'turco', 'turc'],
  'arabic': ['arabiya', 'arabo', 'arabe'],
  'hindi': ['indiano'],
  'greek': ['ellinika', 'greco', 'grec'],
  'hebrew': ['ivrit', 'ebraico', 'hebreu'],
  'czech': ['cestina', 'ceco', 'tcheque'],
  'hungarian': ['magyar', 'ungherese', 'hongrois'],
  'romanian': ['romana', 'rumeno', 'roumain'],
  'ukrainian': ['ukrainska', 'ucraino', 'ukrainien'],
  'bulgarian': ['balgarski', 'bulgaro', 'bulgare'],
  'croatian': ['hrvatski', 'croato', 'croate'],
  'serbian': ['srpski', 'serbo', 'serbe'],
  'slovenian': ['slovenscina', 'sloveno', 'slovene'],
  'slovak': ['slovencina', 'slovacco', 'slovaque'],
  'estonian': ['eesti', 'estone', 'estonien'],
  'latvian': ['latviesu', 'lettone', 'letton'],
  'lithuanian': ['lietuviu', 'lituano', 'lituanien'],
  'persian': ['farsi', 'persiano', 'persan'],
  'indonesian': ['bahasa', 'indonesiano', 'indonesien'],
  'malay': ['melayu', 'malese', 'malais'],
  'thai': ['tailandese', 'thailandais'],
  'vietnamese': ['tieng viet', 'vietnamita', 'vietnamien'],
  'catalan': ['catala', 'catalano'],
  'basque': ['euskara', 'basco'],
  'galician': ['galego', 'galiziano'],
  'icelandic': ['islenska', 'islandese', 'islandais'],
  'macedonian': ['makedonski', 'macedone'],
  'albanian': ['shqip', 'albanese', 'albanais'],
  'bosnian': ['bosanski', 'bosniaco'],
  'bengali': ['bangla'],
  'filipino': ['tagalog', 'filippino'],
  'georgian': ['kartuli', 'georgiano'],
  'armenian': ['hayeren', 'armeno'],
  'burmese': ['birmano'],
  'swahili': ['kiswahili'],
  'kazakh': ['kazako'],
  'mongolian': ['mongolo'],
  'irish': ['gaeilge', 'irlandese'],
  'welsh': ['cymraeg', 'gallese'],
  'latin': ['latino'],
  'esperanto': [],
};

/// Lower case without accents: "Français" is "francais".
String foldLanguage(String text) {
  const from = 'àáâãäåāèéêëēìíîïīòóôõöøōùúûüūçćčñńšśžźżýÿłđ';
  const to = 'aaaaaaaeeeeeiiiiiooooooouuuuucccnnsszzzyyld';
  assert(from.length == to.length);
  final buffer = StringBuffer();
  for (final rune in text.toLowerCase().runes) {
    final char = String.fromCharCode(rune);
    final at = from.indexOf(char);
    buffer.write(at < 0 ? char : to[at]);
  }
  return buffer.toString().trim();
}

/// Whether [query] (as typed) names the language of a subtitle labelled [language] with add-on
/// code [code]: the code itself, the start of any word of the English label ("bra" for
/// "Portuguese (Brazil)"), or the start of the language's own or Italian name ("ital", "tedesco").
bool subtitleLanguageMatches({
  required String language,
  required String code,
  required String query,
}) {
  final q = foldLanguage(query);
  if (q.isEmpty) return true;
  final label = foldLanguage(language);
  if (foldLanguage(code) == q) return true;
  final words = label.split(RegExp(r'[ (),]+')).where((w) => w.isNotEmpty);
  if (label.startsWith(q) || words.any((w) => w.startsWith(q))) return true;
  final base = label.split('(').first.trim();
  // "Spanish (Latin America)" is also "latino"; Brazil's Portuguese is also "brasiliano".
  final aliases = [...?_aliases[base], if (label.contains('latin america')) 'latino'];
  return aliases.any((alias) => alias.startsWith(q) || (q.length >= 4 && q.startsWith(alias)));
}
