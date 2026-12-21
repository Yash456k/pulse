import test from 'node:test';
import assert from 'node:assert/strict';
import { cleanTranscript } from '../src/cleanTranscript.ts';

const CASES = [
  // --- Prompt examples ---
  [
    'prompt example: So, uh, can you, um, open T3 Code?',
    'So, uh, can you, um, open T3 Code?',
    'So, can you open T3 Code?',
  ],
  [
    'prompt example: repeated article chain',
    'the, uh, the, uh, the, uh, the uh sound',
    'the sound',
  ],

  // --- Core fillers & elongated variants ---
  [
    'removes uh, um, uhm, erm and elongated forms',
    'I, uhh, think, umm, we, uhm, should, ermm, deploy now.',
    'I think we should deploy now.',
  ],
  [
    'removes consecutive filler clusters',
    'So, uh, um, erm, open the terminal.',
    'So, open the terminal.',
  ],
  [
    'removes mid-sentence consecutive fillers without commas',
    'I uh um erm think it works.',
    'I think it works.',
  ],
  [
    'removes mid-sentence repeated uhs',
    'I, uh, uh, uh, think so.',
    'I think so.',
  ],
  [
    'handles comma-less filler after intro word without inventing comma',
    'So uh can you open T3 Code?',
    'So can you open T3 Code?',
  ],
  [
    'preserves intro comma with single comma before filler',
    'So, uh can you open T3 Code?',
    'So, can you open T3 Code?',
  ],
  [
    'preserves intro comma with single comma after filler',
    'Well uh, I guess so.',
    'Well, I guess so.',
  ],
  [
    'does not treat mid-sentence intro word as sentence-initial',
    'I said, so, uh, can you check?',
    'I said, so can you check?',
  ],

  // --- Sentence capitalization & boundaries ---
  [
    'capitalizes word after capitalized sentence-start filler',
    'Uh, can you open T3 Code?',
    'Can you open T3 Code?',
  ],
  [
    'preserves lowercase start when sentence-start filler was lowercase',
    'uh, can you open T3 Code?',
    'can you open T3 Code?',
  ],
  [
    'capitalizes after multiple sentence-start fillers',
    'Uh, um, erm, open the file.',
    'Open the file.',
  ],
  [
    'capitalizes after period + filler',
    'I agree. Um, let\'s check the logs.',
    'I agree. Let\'s check the logs.',
  ],
  [
    'capitalizes after question mark and exclamation mark',
    'Really? Uh, maybe. Nice! Erm, ship it.',
    'Really? Maybe. Nice! Ship it.',
  ],
  [
    'removes standalone filler sentences between real sentences',
    'Yes. Uh. Um. Let\'s go.',
    'Yes. Let\'s go.',
  ],
  [
    'removes leading standalone filler sentences and capitalizes',
    'Uh. Um. hello world.',
    'Hello world.',
  ],
  [
    'removes filler at end of sentence 1 and start of sentence 2',
    'I think so, uh. Um, next question.',
    'I think so. Next question.',
  ],
  [
    'handles filler at end of sentence before punctuation',
    'Can you open T3 Code, um?',
    'Can you open T3 Code?',
  ],
  [
    'handles filler before period, exclamation, and combined punct',
    'Open it, uh. Stop, um! Wait, what, erm?!',
    'Open it. Stop! Wait, what?!',
  ],
  [
    'handles bare filler before period',
    'I think so uh.',
    'I think so.',
  ],
  [
    'handles trailing filler with no terminal punctuation',
    'Open the file, uh',
    'Open the file',
  ],
  [
    'handles trailing filler with trailing comma and space',
    'Open the file, uh, ',
    'Open the file',
  ],
  [
    'returns empty string for filler-only inputs',
    'Uh, um, erm.',
    '',
  ],
  [
    'returns empty string for filler-only ellipsis',
    'Uh...',
    '',
  ],
  [
    'returns empty string for bare filler with spaces',
    '  uh, um  ',
    '',
  ],
  [
    'handles filler after intro word at end of sentence without stray comma',
    'So, uh.',
    'So.',
  ],
  [
    'capitalizes intro word after leading filler and keeps its comma',
    'Uh, so, um, can you open it?',
    'So, can you open it?',
  ],

  // --- Punctuation: colons, semicolons, ellipses, dashes, parens, newlines ---
  [
    'handles filler after colon preserving case',
    'Note: uh, check this. Summary: Uh, check that.',
    'Note: check this. Summary: Check that.',
  ],
  [
    'handles filler after semicolon',
    'Wait; um, let\'s verify first.',
    'Wait; let\'s verify first.',
  ],
  [
    'handles ellipses around fillers',
    'Wait... uh... okay. I think, uh... maybe. Wait... um, fine.',
    'Wait... okay. I think... maybe. Wait... fine.',
  ],
  [
    'handles leading and trailing ellipsis with fillers',
    'Uh... what happened? I think so, uh...',
    'What happened? I think so...',
  ],
  [
    'handles paired em-dashes around filler',
    'I think — uh — we should go.',
    'I think we should go.',
  ],
  [
    'handles single em-dash with filler',
    'I think — uh, we should go. Also, I think, uh — maybe.',
    'I think — we should go. Also, I think — maybe.',
  ],
  [
    'handles leading filler with em-dash',
    'Uh — wait a second.',
    'Wait a second.',
  ],
  [
    'handles cut-off trailing hyphen attached directly to filler',
    'the uh- sound and the, uh- the sound',
    'the sound and the sound',
  ],
  [
    'handles comma-joined fillers without internal space',
    'So, uh,um, open it.',
    'So, open it.',
  ],
  [
    'handles filler inside parenthetical phrase',
    'Open it (um, the HUD) and (Uh, maybe) check (this, uh).',
    'Open it (the HUD) and (Maybe) check (this).',
  ],
  [
    'preserves newlines and indentation across multiline transcripts',
    'First line.\nUh, second line.\n  Um, indented line.\nFourth, uh\nFifth.',
    'First line.\nSecond line.\n  Indented line.\nFourth\nFifth.',
  ],
  [
    'removes filler-only line without creating blank line',
    'First line.\nUh.\nSecond line.',
    'First line.\nSecond line.',
  ],
  [
    'preserves CRLF line endings',
    'Line 1.\r\nUh, line 2.\r\n',
    'Line 1.\r\nLine 2.\r\n',
  ],

  // --- Repeated articles caused by fillers (and anti-over-dedup) ---
  [
    'collapses repeated capitalized The across fillers',
    'The, uh, the, um, the sound',
    'The sound',
  ],
  [
    'capitalizes and collapses repeated article after leading filler',
    'Uh, the, uh, the sound',
    'The sound',
  ],
  [
    'collapses repeated a and an across fillers',
    'I saw a, uh, a cat and an, um, an owl.',
    'I saw a cat and an owl.',
  ],
  [
    'collapses sentence-start A across filler but not mid-sentence label A',
    'A, uh, a cat. Plan A, uh, a backup.',
    'A cat. Plan A a backup.',
  ],
  [
    'collapses repeated articles with mixed comma patterns',
    'the, uh, the uh, the, um, sound',
    'the sound',
  ],
  [
    'collapses repeated article after intro word',
    'So, uh, the, um, the file is ready.',
    'So, the file is ready.',
  ],
  [
    'collapses trailing repeated article followed by trailing filler',
    'Check the, uh, the, uh',
    'Check the',
  ],
  [
    'does not collapse quoted article after filler',
    'the, uh, "the" sound',
    'the "the" sound',
  ],
  [
    'does not deduplicate repeated words without fillers',
    'the the sound and she had had enough that that works',
    'the the sound and she had had enough that that works',
  ],
  [
    'does not deduplicate intentional non-article repetitions across fillers',
    'I know that, uh, that works. It was very, um, very fast. He had, uh, had enough.',
    'I know that that works. It was very very fast. He had had enough.',
  ],
  [
    'preserves natural word like even when repeated across a filler',
    'I like, uh, like this layout, it is like really clean.',
    'I like like this layout, it is like really clean.',
  ],

  // --- Preservation: names, casing, numbers, code, identifiers, URLs, quotes, uh-huh ---
  [
    'preserves camelCase and brand casing after sentence-start filler',
    'Uh, iPhone works. Um, macOS works. Erm, getUserData works. Uh, eBay works.',
    'iPhone works. macOS works. getUserData works. eBay works.',
  ],
  [
    'preserves names and all-caps acronyms containing filler substrings or matching them',
    'The, uh, the ERM team and UM students met Dr. Umberto and Uma at the ER.',
    'The ERM team and UM students met Dr. Umberto and Uma at the ER.',
  ],
  [
    'preserves uh-huh, uh-oh, uh-uh, mm-hmm',
    'Uh-huh, um, that works. Uh-oh, wait. Uh-uh, nope. Mm-hmm.',
    'Uh-huh, that works. Uh-oh, wait. Uh-uh, nope. Mm-hmm.',
  ],
  [
    'preserves numbers, currency, times, and units',
    'There are, um, 42 items at $1,250.50 by 6:51 pm, thickness 50um or 50 (um).',
    'There are 42 items at $1,250.50 by 6:51 pm, thickness 50um or 50 (um).',
  ],
  [
    'preserves inline code and fenced code blocks verbatim',
    'Run `const um = "uh";` and, uh, check:\n```ts\nconst uh = "um"; // erm\n```\nThen, um, exit.',
    'Run `const um = "uh";` and check:\n```ts\nconst uh = "um"; // erm\n```\nThen exit.',
  ],
  [
    'preserves identifiers, paths, flags, sigils, and function calls',
    'Edit, uh, um_count, uhValue, config.erm, src/um/uh.ts, /tmp/uh, C:\\um\\uh.txt, --um, -uh, @um/pkg, $uh, #erm, fn(um, uh), arr[um], and um().',
    'Edit um_count, uhValue, config.erm, src/um/uh.ts, /tmp/uh, C:\\um\\uh.txt, --um, -uh, @um/pkg, $uh, #erm, fn(um, uh), arr[um], and um().',
  ],
  [
    'preserves bare code assignments involving um/uh',
    'const um = 1; let x = um + 2; if (uh === 0) return;',
    'const um = 1; let x = um + 2; if (uh === 0) return;',
  ],
  [
    'preserves URLs and emails with filler segments',
    'Open, uh, https://example.com/uh/um?erm=1#uh and www.um.org/uh, um, or mail um@example.com (https://en.wikipedia.org/wiki/Test_(uh)).',
    'Open https://example.com/uh/um?erm=1#uh and www.um.org/uh or mail um@example.com (https://en.wikipedia.org/wiki/Test_(uh)).',
  ],
  [
    'preserves double-quoted and single-quoted literals while handling contractions',
    'He said, uh, "So, uh, hello" and don\'t, um, type \'um\' or \'don\'t say uh\' or “erm” or ‘uh’.',
    'He said "So, uh, hello" and don\'t type \'um\' or \'don\'t say uh\' or “erm” or ‘uh’.',
  ],
  [
    'handles plural possessive apostrophe alongside single-quoted literal',
    "The users', uh, 'um' setting.",
    "The users' 'um' setting.",
  ],
  [
    'handles leading apostrophe abbreviation alongside single-quoted literal',
    "In the '90s, uh, we used 'um' a lot.",
    "In the '90s we used 'um' a lot.",
  ],

  // --- Multilingual ---
  [
    'preserves French words with diacritics before um (no ASCII \\b bug)',
    'Le muséum d\'histoire naturelle et le linoléum.',
    'Le muséum d\'histoire naturelle et le linoléum.',
  ],
  [
    'preserves clean Hindi, Japanese, and Spanish text unchanged',
    'नमस्ते, आज मौसम अच्छा है। これはテストです。 Hola, ¿cómo estás?',
    'नमस्ते, आज मौसम अच्छा है। これはテストです。 Hola, ¿cómo estás?',
  ],
  [
    'removes English filler inside Hindi sentence cleanly',
    'यह, uh, काम कर रहा है।',
    'यह काम कर रहा है।',
  ],
  [
    'removes English filler inside Japanese sentence cleanly',
    'これ、uh、確認して。',
    'これ、確認して。',
  ],
  [
    'handles Spanish inverted question mark capitalization',
    'Hola, uh, ¿cómo estás? Uh, ¿dónde está?',
    'Hola, ¿cómo estás? ¿Dónde está?',
  ],
  [
    'capitalizes accented Unicode letter after sentence-start filler',
    'Uh, über cool.',
    'Über cool.',
  ],

  // --- Clean input invariance ---
  [
    'returns empty string unchanged',
    '',
    '',
  ],
  [
    'returns whitespace-only clean string unchanged',
    '   \t  ',
    '   \t  ',
  ],
  [
    'does not touch clean text with extra spaces, discourse words, or quirks',
    '  So, like, you know, I mean...  actually   it works!  ',
    '  So, like, you know, I mean...  actually   it works!  ',
  ],
];

for (const [name, input, expected] of CASES) {
  test(name, () => {
    const actual = cleanTranscript(input);
    assert.equal(actual, expected);
    // Idempotency: running cleanTranscript twice must never change the output further
    assert.equal(cleanTranscript(actual), actual, 'output should be idempotent');
  });
}

test('performance: handles long transcript linearly and quickly', () => {
  const chunk = 'So, uh, can you, um, open the, uh, the, uh, file at https://example.com/um? ';
  const input = chunk.repeat(500);
  const expected = 'So, can you open the file at https://example.com/um? '.repeat(500);

  const start = performance.now();
  const actual = cleanTranscript(input);
  const elapsedMs = performance.now() - start;

  assert.equal(actual, expected);
  assert.ok(elapsedMs < 250, `expected <250ms, took ${elapsedMs.toFixed(1)}ms`);
});
