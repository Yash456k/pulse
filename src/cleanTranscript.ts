/**
 * Conservative local transcript filler remover.
 *
 * Removes standalone spoken hesitation fillers ("uh", "um", "uhm", "erm" and
 * elongated variants like "uhh", "umm", "ermm"), repairs surrounding
 * punctuation and sentence capitalization, and collapses repeated English
 * articles caused directly by those fillers (e.g. "the, uh, the sound" ->
 * "the sound").
 *
 * Clean inputs without removable fillers are returned verbatim.
 */

type TokenKind = 'word' | 'protected' | 'space' | 'newline' | 'punct';

interface Token {
  kind: TokenKind;
  raw: string;
  isFiller?: boolean;
}

const CANDIDATE_FILLER_RE =
  /(?:^|[^\p{L}\p{M}\p{N}_-])(?:[Uu]h+m*|[Uu]m+|[Ee]rm+)(?=$|[^\p{L}\p{M}\p{N}_-]|-(?![\p{L}\p{M}\p{N}_]))/u;

const FILLER_WORD_RE = /^(?:[Uu]h+m*|[Uu]m+|[Ee]rm+)$/;

const ARTICLES = new Set(['a', 'an', 'the']);

const SENTENCE_INTRO_WORDS = new Set([
  'so',
  'well',
  'yes',
  'yeah',
  'yep',
  'no',
  'nope',
  'nah',
  'ok',
  'okay',
  'alright',
  'hey',
  'hi',
  'hello',
  'hola',
  'wait',
  'actually',
  'anyway',
  'anyways',
  'basically',
  'honestly',
  'frankly',
  'seriously',
  'literally',
  'however',
  'therefore',
  'meanwhile',
  'otherwise',
  'instead',
  'also',
  'plus',
  'first',
  'second',
  'third',
  'finally',
  'next',
  'now',
  'right',
  'sure',
  'look',
  'listen',
  'please',
  'sorry',
  'thanks',
  'oh',
  'ah',
  'hmm',
  'like',
  'uh-huh',
  'uh-uh',
  'uh-oh',
  'mm-hmm',
]);

const CODE_OPERATORS = new Set([
  '=',
  '==',
  '===',
  '!=',
  '!==',
  ':=',
  '+=',
  '-=',
  '*=',
  '/=',
  '=>',
  '->',
  '::',
  '<',
  '>',
  '<=',
  '>=',
  '+',
  '*',
  '%',
  '&',
  '&&',
  '|',
  '||',
  '^',
]);

const WORD_CHAR_RE = /[\p{L}\p{M}\p{N}]/u;
const IDENT_CHAR_RE = /[\p{L}\p{M}\p{N}_]/u;
const LOWER_START_RE = /^\p{Ll}/u;
const ANY_UPPER_RE = /\p{Lu}/u;
const UPPER_START_RE = /^\p{Lu}/u;
const CJK_CHAR_RE = /[\u3040-\u30ff\u3400-\u4dbf\u4e00-\u9fff\uac00-\ud7af]/;

// Sticky (/y) patterns avoid O(n^2) substring slicing on large transcripts.
const URL_STICKY_RE = /(?:https?:\/\/|www\.)[^\s<>"'`]+/iy;
const EMAIL_STICKY_RE = /[\p{L}\p{N}._%+-]+@[\p{L}\p{N}.-]+\.[\p{L}]{2,}/uy;
const PATH_START_STICKY_RE = /(?:[A-Za-z]:\\|\.\.?[/\\]|\/[\p{L}\p{N}._-])/uy;
const CLI_FLAG_STICKY_RE = /--?[\p{L}\p{N}][\p{L}\p{N}_-]*/uy;
const SIGIL_IDENT_STICKY_RE = /[@$#][\p{L}\p{N}_./-]+/uy;
const NUMBER_STICKY_RE = /\d+(?:[.,:/-]\d+)*(?:[\p{L}%]+)?/uy;
const MULTI_OP_STICKY_RE = /(?:===|!==|==|!=|<=|>=|:=|\+=|-=|\*=|\/=|=>|->|::|&&|\|\|)/y;
const SENTENCE_END_PUNCT_RE = /^[.?!]+$/;

function execAt(re: RegExp, text: string, index: number): string | null {
  re.lastIndex = index;
  const match = re.exec(text);
  return match ? match[0] : null;
}

function isWordChar(ch: string | undefined): boolean {
  return ch !== undefined && WORD_CHAR_RE.test(ch);
}

function isIdentChar(ch: string | undefined): boolean {
  return ch !== undefined && IDENT_CHAR_RE.test(ch);
}

function isWhitespace(ch: string | undefined): boolean {
  return ch === ' ' || ch === '\t' || ch === '\r' || ch === '\n';
}

function isComma(t: Token | undefined): boolean {
  return t !== undefined && t.kind === 'punct' && (t.raw === ',' || t.raw === '，' || t.raw === '、');
}

function isCjkComma(t: Token | undefined): boolean {
  return t !== undefined && t.kind === 'punct' && (t.raw === '、' || t.raw === '，');
}

function isSentenceEnd(t: Token | undefined): boolean {
  return (
    t !== undefined &&
    t.kind === 'punct' &&
    (SENTENCE_END_PUNCT_RE.test(t.raw) ||
      t.raw === '。' ||
      t.raw === '！' ||
      t.raw === '？' ||
      t.raw === '।')
  );
}

function isEllipsis(t: Token | undefined): boolean {
  return t !== undefined && t.kind === 'punct' && (t.raw === '...' || t.raw === '…');
}

function isDash(t: Token | undefined): boolean {
  return (
    t !== undefined &&
    t.kind === 'punct' &&
    (t.raw === '—' || t.raw === '–' || t.raw === '--' || t.raw === '-')
  );
}

function isColonOrSemi(t: Token | undefined): boolean {
  return (
    t !== undefined &&
    t.kind === 'punct' &&
    (t.raw === ':' || t.raw === ';' || t.raw === '：' || t.raw === '；')
  );
}

function isOpenDelim(t: Token | undefined): boolean {
  return (
    t !== undefined &&
    t.kind === 'punct' &&
    (t.raw === '(' || t.raw === '[' || t.raw === '{' || t.raw === '（' || t.raw === '【')
  );
}

function isCloseDelim(t: Token | undefined): boolean {
  return (
    t !== undefined &&
    t.kind === 'punct' &&
    (t.raw === ')' || t.raw === ']' || t.raw === '}' || t.raw === '）' || t.raw === '】')
  );
}

function isPausePunct(t: Token | undefined): boolean {
  return isComma(t) || isEllipsis(t) || isDash(t);
}

function isCjkToken(t: Token | undefined): boolean {
  return t !== undefined && CJK_CHAR_RE.test(t.raw);
}

function isMatchingDelimPair(open: Token | undefined, close: Token | undefined): boolean {
  if (!open || !close || open.kind !== 'punct' || close.kind !== 'punct') {
    return false;
  }
  return (
    (open.raw === '(' && close.raw === ')') ||
    (open.raw === '[' && close.raw === ']') ||
    (open.raw === '{' && close.raw === '}') ||
    (open.raw === '（' && close.raw === '）') ||
    (open.raw === '【' && close.raw === '】')
  );
}

function findMatchingBalanced(
  text: string,
  openIndex: number,
  openChar: string,
  closeChar: string,
): number {
  let depth = 0;
  for (let idx = openIndex; idx < text.length; idx++) {
    const ch = text[idx];
    if (ch === '\n' || ch === '\r') {
      return -1;
    }
    if (ch === openChar) {
      depth++;
    } else if (ch === closeChar) {
      depth--;
      if (depth === 0) {
        return idx;
      }
    }
  }
  return -1;
}

function trimUrlTrailingPunct(url: string): string {
  let end = url.length;
  while (end > 0) {
    const ch = url[end - 1];
    if (ch === '.' || ch === ',' || ch === ';' || ch === ':' || ch === '!' || ch === '?') {
      end--;
      continue;
    }
    if (ch === ')' || ch === ']' || ch === '}') {
      const openCh = ch === ')' ? '(' : ch === ']' ? '[' : '{';
      let opens = 0;
      let closes = 0;
      for (let k = 0; k < end; k++) {
        if (url[k] === openCh) opens++;
        else if (url[k] === ch) closes++;
      }
      if (closes > opens) {
        end--;
        continue;
      }
    }
    break;
  }
  return url.slice(0, end);
}

function tokenize(text: string): Token[] {
  const tokens: Token[] = [];
  const len = text.length;
  let i = 0;

  while (i < len) {
    const ch = text[i];

    // 1. Newlines
    if (ch === '\r' && text[i + 1] === '\n') {
      tokens.push({ kind: 'newline', raw: '\r\n' });
      i += 2;
      continue;
    }
    if (ch === '\n') {
      tokens.push({ kind: 'newline', raw: '\n' });
      i += 1;
      continue;
    }

    // 2. Horizontal spaces
    if (ch === ' ' || ch === '\t') {
      let j = i + 1;
      while (j < len && (text[j] === ' ' || text[j] === '\t')) {
        j++;
      }
      tokens.push({ kind: 'space', raw: text.slice(i, j) });
      i = j;
      continue;
    }

    // 3. Fenced code block
    if (ch === '`' && text.startsWith('```', i)) {
      const close = text.indexOf('```', i + 3);
      const end = close === -1 ? len : close + 3;
      tokens.push({ kind: 'protected', raw: text.slice(i, end) });
      i = end;
      continue;
    }

    // 4. Inline backtick code span
    if (ch === '`') {
      let j = i + 1;
      while (j < len && text[j] !== '`' && text[j] !== '\n' && text[j] !== '\r') {
        j++;
      }
      if (j < len && text[j] === '`') {
        tokens.push({ kind: 'protected', raw: text.slice(i, j + 1) });
        i = j + 1;
        continue;
      }
      tokens.push({ kind: 'punct', raw: '`' });
      i += 1;
      continue;
    }

    // 5. Double-quoted string (straight or curly)
    if (ch === '"' || ch === '“') {
      const closeCh = ch === '"' ? '"' : '”';
      let j = i + 1;
      let found = -1;
      while (j < len && text[j] !== '\n' && text[j] !== '\r') {
        if (ch === '"' && text[j] === '\\' && j + 1 < len) {
          j += 2;
          continue;
        }
        if (text[j] === closeCh) {
          found = j;
          break;
        }
        j++;
      }
      if (found !== -1) {
        tokens.push({ kind: 'protected', raw: text.slice(i, found + 1) });
        i = found + 1;
        continue;
      }
      tokens.push({ kind: 'punct', raw: ch });
      i += 1;
      continue;
    }

    // 6. Single-quoted literal (straight or curly), avoiding contractions & leading apostrophes ('90s)
    if ((ch === "'" && !isWordChar(text[i - 1])) || ch === '‘') {
      const closeCh = ch === "'" ? "'" : '’';
      let j = i + 1;
      let found = -1;
      while (j < len && text[j] !== '\n' && text[j] !== '\r') {
        if (ch === "'" && text[j] === '\\' && j + 1 < len) {
          j += 2;
          continue;
        }
        // If we encounter another opening straight quote (e.g. `'90s, uh, 'um'`), abort outer quote
        if (ch === "'" && text[j] === "'" && isWhitespace(text[j - 1]) && isWordChar(text[j + 1])) {
          break;
        }
        if (text[j] === closeCh && !isWordChar(text[j + 1])) {
          found = j;
          break;
        }
        j++;
      }
      if (found !== -1) {
        tokens.push({ kind: 'protected', raw: text.slice(i, found + 1) });
        i = found + 1;
        continue;
      }
      tokens.push({ kind: 'punct', raw: ch });
      i += 1;
      continue;
    }

    // 7. URLs
    if (
      ch === 'h' ||
      ch === 'H' ||
      ch === 'w' ||
      ch === 'W'
    ) {
      const urlRaw = execAt(URL_STICKY_RE, text, i);
      if (urlRaw) {
        const cleanUrl = trimUrlTrailingPunct(urlRaw);
        if (cleanUrl.length > 0) {
          tokens.push({ kind: 'protected', raw: cleanUrl });
          i += cleanUrl.length;
          continue;
        }
      }
    }

    // 8. Emails
    if (isWordChar(ch)) {
      const emailRaw = execAt(EMAIL_STICKY_RE, text, i);
      if (emailRaw) {
        tokens.push({ kind: 'protected', raw: emailRaw });
        i += emailRaw.length;
        continue;
      }
    }

    // 9. File paths (absolute, relative, Windows drive paths)
    if (
      (ch === '/' || ch === '.' || (text[i + 1] === ':' && text[i + 2] === '\\')) &&
      (i === 0 || isWhitespace(text[i - 1]) || text[i - 1] === '(') &&
      execAt(PATH_START_STICKY_RE, text, i) !== null
    ) {
      let j = i;
      while (j < len && !isWhitespace(text[j]) && !`"'\`<>()[]{};!?`.includes(text[j])) {
        j++;
      }
      while (j > i && (text[j - 1] === '.' || text[j - 1] === ',' || text[j - 1] === ':')) {
        j--;
      }
      if (j > i) {
        tokens.push({ kind: 'protected', raw: text.slice(i, j) });
        i = j;
        continue;
      }
    }

    // 10. CLI flags (--flag, -f) when preceded by boundary
    if (ch === '-' && (i === 0 || isWhitespace(text[i - 1]))) {
      const flagRaw = execAt(CLI_FLAG_STICKY_RE, text, i);
      if (flagRaw) {
        tokens.push({ kind: 'protected', raw: flagRaw });
        i += flagRaw.length;
        continue;
      }
    }

    // 11. Sigil identifiers (@user, $var, #tag)
    if ((ch === '@' || ch === '$' || ch === '#') && (i === 0 || !isWordChar(text[i - 1]))) {
      const sigilRaw = execAt(SIGIL_IDENT_STICKY_RE, text, i);
      if (sigilRaw) {
        let raw = sigilRaw;
        while (raw.endsWith('.')) {
          raw = raw.slice(0, -1);
        }
        if (raw.length > 1) {
          tokens.push({ kind: 'protected', raw });
          i += raw.length;
          continue;
        }
      }
    }

    // 12. Numbers (with decimals, thousands commas, times, units like 50um)
    if (ch >= '0' && ch <= '9') {
      const numRaw = execAt(NUMBER_STICKY_RE, text, i);
      if (numRaw) {
        tokens.push({ kind: 'protected', raw: numRaw });
        i += numRaw.length;
        continue;
      }
    }

    // 13. Words, hyphenated words, contractions, and code identifiers
    if (isIdentChar(ch)) {
      let j = i;
      let isCodeLike = ch === '_';

      while (j < len) {
        const cur = text[j];
        if (isIdentChar(cur)) {
          if (cur === '_') isCodeLike = true;
          j++;
          continue;
        }
        // Apostrophe inside contraction (e.g. don't, O'Brien)
        if ((cur === "'" || cur === '’') && isWordChar(text[j + 1])) {
          j++;
          continue;
        }
        // Single hyphen inside compound word (e.g. uh-huh, self-check)
        if (cur === '-' && isIdentChar(text[j + 1])) {
          j++;
          continue;
        }
        // Code/path joiners: ., /, \, ::, ->, =>
        if ((cur === '.' || cur === '/' || cur === '\\') && isIdentChar(text[j + 1])) {
          isCodeLike = true;
          j++;
          continue;
        }
        if (
          (text.startsWith('::', j) || text.startsWith('->', j) || text.startsWith('=>', j)) &&
          isIdentChar(text[j + 2])
        ) {
          isCodeLike = true;
          j += 2;
          continue;
        }
        break;
      }

      // Immediately attached function call or index expression: fn(...) or arr[...]
      if (j < len && (text[j] === '(' || text[j] === '[')) {
        const openCh = text[j];
        const closeCh = openCh === '(' ? ')' : ']';
        const matchClose = findMatchingBalanced(text, j, openCh, closeCh);
        if (matchClose !== -1) {
          tokens.push({ kind: 'protected', raw: text.slice(i, matchClose + 1) });
          i = matchClose + 1;
          continue;
        }
      }

      const raw = text.slice(i, j);
      tokens.push({ kind: isCodeLike ? 'protected' : 'word', raw });
      i = j;
      continue;
    }

    // 14. Multi-char punctuation: ellipsis, dashes, operators, sentence-end clusters
    if (ch === '.' && text.startsWith('...', i)) {
      tokens.push({ kind: 'punct', raw: '...' });
      i += 3;
      continue;
    }
    if (ch === '…' || ch === '—' || ch === '–') {
      tokens.push({ kind: 'punct', raw: ch });
      i += 1;
      continue;
    }
    if (ch === '-' && text.startsWith('--', i)) {
      tokens.push({ kind: 'punct', raw: '--' });
      i += 2;
      continue;
    }

    const opRaw = execAt(MULTI_OP_STICKY_RE, text, i);
    if (opRaw) {
      tokens.push({ kind: 'punct', raw: opRaw });
      i += opRaw.length;
      continue;
    }

    if (ch === '.' || ch === '?' || ch === '!') {
      let j = i + 1;
      while (j < len && (text[j] === '?' || text[j] === '!')) {
        j++;
      }
      tokens.push({ kind: 'punct', raw: text.slice(i, j) });
      i = j;
      continue;
    }

    // 15. Any other single punctuation character
    tokens.push({ kind: 'punct', raw: ch });
    i += 1;
  }

  return tokens;
}

function findPrevNonSpace(tokens: Token[], idx: number): Token | undefined {
  for (let k = idx - 1; k >= 0; k--) {
    if (tokens[k].kind !== 'space') return tokens[k];
  }
  return undefined;
}

function findNextNonSpace(tokens: Token[], idx: number): Token | undefined {
  for (let k = idx + 1; k < tokens.length; k++) {
    if (tokens[k].kind !== 'space') return tokens[k];
  }
  return undefined;
}

function markRemovableFillers(tokens: Token[]): number {
  let count = 0;
  for (let i = 0; i < tokens.length; i++) {
    const tok = tokens[i];
    if (tok.kind !== 'word' || !FILLER_WORD_RE.test(tok.raw)) {
      continue;
    }
    const prev = findPrevNonSpace(tokens, i);
    const next = findNextNonSpace(tokens, i);

    // Protect code expressions like `const um = 1` or `x = um`
    if (prev && prev.kind === 'punct' && CODE_OPERATORS.has(prev.raw)) {
      continue;
    }
    if (next && next.kind === 'punct' && CODE_OPERATORS.has(next.raw)) {
      continue;
    }

    // Protect parenthesized standalone units/tuples like `(um)` or `[uh]`
    if (isMatchingDelimPair(prev, next)) {
      continue;
    }

    tok.isFiller = true;
    count++;
  }
  return count;
}

function capitalizeWord(word: string): string {
  if (!LOWER_START_RE.test(word) || ANY_UPPER_RE.test(word)) {
    return word;
  }
  const cp = word.codePointAt(0);
  if (cp === undefined) return word;
  const first = String.fromCodePoint(cp);
  return first.toUpperCase() + word.slice(first.length);
}

function isSentenceInitialWordAt(out: Token[], wordIdx: number): boolean {
  if (wordIdx < 0 || wordIdx >= out.length) return false;
  const tok = out[wordIdx];
  if (tok.kind !== 'word') return false;
  for (let k = wordIdx - 1; k >= 0; k--) {
    const prev = out[k];
    if (prev.kind === 'space') continue;
    if (prev.kind === 'newline' || isSentenceEnd(prev) || isOpenDelim(prev)) {
      return true;
    }
    if (prev.kind === 'punct' && (prev.raw === '¿' || prev.raw === '¡')) {
      continue;
    }
    return false;
  }
  return true;
}

function isCollapsibleArticleAt(out: Token[], wordIdx: number): boolean {
  if (wordIdx < 0 || wordIdx >= out.length) return false;
  const tok = out[wordIdx];
  if (tok.kind !== 'word') return false;
  const lower = tok.raw.toLowerCase();
  if (!ARTICLES.has(lower)) return false;
  // Mid-sentence uppercase "A" is usually a grade/label (e.g. "Plan A, uh, a backup").
  if (tok.raw === 'A' && !isSentenceInitialWordAt(out, wordIdx)) {
    return false;
  }
  return true;
}

function popTrailingSpaces(out: Token[]): Token[] {
  const popped: Token[] = [];
  while (out.length > 0 && out[out.length - 1].kind === 'space') {
    popped.push(out.pop()!);
  }
  popped.reverse();
  return popped;
}

function skipHorizontalSpaces(tokens: Token[], start: number): number {
  let j = start;
  while (j < tokens.length && tokens[j].kind === 'space') {
    j++;
  }
  return j;
}

function findLastNonSpaceIndex(out: Token[]): number {
  for (let k = out.length - 1; k >= 0; k--) {
    if (out[k].kind !== 'space') return k;
  }
  return -1;
}

function needsSpaceBetween(left: Token | undefined, right: Token | undefined): boolean {
  if (!left || !right) return false;
  if (isCjkToken(left) && isCjkToken(right)) return false;
  return true;
}

/**
 * Conservatively removes spoken hesitation fillers ("uh", "um", "uhm", "erm")
 * from a transcript while preserving clean text, code, URLs, quotes, names,
 * casing, numbers, and intentional phrasing.
 */
export function cleanTranscript(text: string): string {
  if (!text || !CANDIDATE_FILLER_RE.test(text)) {
    return text;
  }

  const tokens = tokenize(text);
  if (markRemovableFillers(tokens) === 0) {
    return text;
  }

  const out: Token[] = [];
  let pendingCap = false;
  let pendingFillerGap = false;
  let i = 0;

  while (i < tokens.length) {
    const tok = tokens[i];

    if (!tok.isFiller) {
      // Collapse repeated English articles caused directly by a removed filler
      if (pendingFillerGap && tok.kind !== 'space') {
        pendingFillerGap = false;
        if (tok.kind === 'word' && ARTICLES.has(tok.raw.toLowerCase())) {
          const prevIdx = findLastNonSpaceIndex(out);
          if (
            prevIdx >= 0 &&
            isCollapsibleArticleAt(out, prevIdx) &&
            out[prevIdx].raw.toLowerCase() === tok.raw.toLowerCase()
          ) {
            popTrailingSpaces(out);
            i++;
            continue;
          }
        }
      }

      // Apply pending sentence-start capitalization
      if (pendingCap) {
        if (tok.kind === 'word') {
          pendingCap = false;
          const capRaw = capitalizeWord(tok.raw);
          out.push(capRaw === tok.raw ? tok : { kind: 'word', raw: capRaw });
          i++;
          continue;
        }
        if (tok.kind === 'protected') {
          pendingCap = false;
        } else if (tok.kind === 'punct' && tok.raw !== '¿' && tok.raw !== '¡') {
          pendingCap = false;
        }
      }

      out.push(tok);
      i++;
      continue;
    }

    // --- Group consecutive fillers separated only by spaces and pause punctuation ---
    const runStart = i;
    let runEnd = i;
    while (true) {
      let scan = runEnd + 1;
      while (
        scan < tokens.length &&
        (tokens[scan].kind === 'space' || isPausePunct(tokens[scan]))
      ) {
        scan++;
      }
      if (scan < tokens.length && tokens[scan].isFiller) {
        runEnd = scan;
        continue;
      }
      break;
    }

    const firstFillerCap = UPPER_START_RE.test(tokens[runStart].raw);

    // --- Inspect LEFT context ---
    const leftSpaces = popTrailingSpaces(out);
    const leftTok = out.length > 0 ? out[out.length - 1] : undefined;

    const leftIsBos = leftTok === undefined;
    const leftIsNewline = leftTok?.kind === 'newline';
    const leftIsSentenceEnd = isSentenceEnd(leftTok);
    const leftIsOpenDelim = isOpenDelim(leftTok);
    const leftIsColonSemi = isColonOrSemi(leftTok);
    const leftIsComma = isComma(leftTok);
    const leftIsEllipsis = isEllipsis(leftTok);
    const leftIsDash = isDash(leftTok);
    const isAtSentenceStart = leftIsBos || leftIsNewline || leftIsSentenceEnd;

    let leftWordIdx = -1;
    if (leftIsComma) {
      leftWordIdx = findLastNonSpaceIndex(out.slice(0, out.length - 1));
    } else if (leftTok && leftTok.kind === 'word') {
      leftWordIdx = out.length - 1;
    }
    const isLeftSentenceIntroWord =
      leftWordIdx >= 0 &&
      isSentenceInitialWordAt(out, leftWordIdx) &&
      SENTENCE_INTRO_WORDS.has(out[leftWordIdx].raw.toLowerCase());

    // --- Inspect RIGHT context ---
    const afterFillerSpaceEnd = skipHorizontalSpaces(tokens, runEnd + 1);
    const rightFirst = afterFillerSpaceEnd < tokens.length ? tokens[afterFillerSpaceEnd] : undefined;

    const rightHasComma = isComma(rightFirst);
    const rightHasEllipsis = isEllipsis(rightFirst);
    const rightHasDash = isDash(rightFirst);
    const rightHasAttachedCutoffHyphen =
      afterFillerSpaceEnd === runEnd + 1 &&
      rightFirst !== undefined &&
      rightFirst.kind === 'punct' &&
      rightFirst.raw === '-';
    const rightHasSentenceEnd = isSentenceEnd(rightFirst);
    const rightHasPause = rightHasComma || rightHasEllipsis || rightHasDash;

    const afterRightPunctIdx =
      rightHasPause || rightHasSentenceEnd
        ? skipHorizontalSpaces(tokens, afterFillerSpaceEnd + 1)
        : afterFillerSpaceEnd;
    const afterRight = afterRightPunctIdx < tokens.length ? tokens[afterRightPunctIdx] : undefined;

    // --- Case 1: Standalone filler sentence (e.g. "Uh.", "Yes. Uh. Um. Go.", "Uh...") ---
    const isStandaloneEllipsisSentence =
      isAtSentenceStart &&
      rightHasEllipsis &&
      (afterRight === undefined || afterRight.kind === 'newline');

    if ((isAtSentenceStart && rightHasSentenceEnd) || isStandaloneEllipsisSentence) {
      if (firstFillerCap) {
        pendingCap = true;
      }
      let nextIdx = afterRightPunctIdx;
      const nextTok = nextIdx < tokens.length ? tokens[nextIdx] : undefined;

      if ((leftIsBos || leftIsNewline) && nextTok?.kind === 'newline') {
        nextIdx++;
      } else if (leftIsSentenceEnd && nextTok !== undefined && nextTok.kind !== 'newline') {
        out.push({ kind: 'space', raw: ' ' });
      } else if (
        (leftIsBos || leftIsNewline) &&
        leftSpaces.length > 0 &&
        nextTok !== undefined &&
        nextTok.kind !== 'newline'
      ) {
        out.push(...leftSpaces);
      }

      i = nextIdx;
      continue;
    }

    // --- Case 2: Sentence/clause-start filler (BOS, newline, sentence end, open delim, colon/semi) ---
    if (isAtSentenceStart || leftIsOpenDelim || leftIsColonSemi) {
      if (firstFillerCap) {
        pendingCap = true;
      }

      let nextIdx = rightHasPause ? afterRightPunctIdx : afterFillerSpaceEnd;
      const nextTok = nextIdx < tokens.length ? tokens[nextIdx] : undefined;

      if ((leftIsBos || leftIsNewline) && nextTok?.kind === 'newline') {
        nextIdx++;
      } else if (
        (leftIsSentenceEnd || leftIsColonSemi) &&
        nextTok !== undefined &&
        nextTok.kind !== 'newline' &&
        !isCloseDelim(nextTok)
      ) {
        out.push({ kind: 'space', raw: ' ' });
      } else if (
        (leftIsBos || leftIsNewline) &&
        leftSpaces.length > 0 &&
        nextTok !== undefined &&
        nextTok.kind !== 'newline'
      ) {
        out.push(...leftSpaces);
      }

      i = nextIdx;
      continue;
    }

    // --- Case 3: End of sentence / clause / line / string / closing delimiter ---
    const isFillerAtEnd =
      rightFirst === undefined ||
      rightFirst.kind === 'newline' ||
      rightHasSentenceEnd ||
      isCloseDelim(rightFirst) ||
      (rightHasPause &&
        (afterRight === undefined || afterRight.kind === 'newline' || isCloseDelim(afterRight)));

    if (isFillerAtEnd) {
      if (leftIsComma || leftIsDash) {
        out.pop();
        popTrailingSpaces(out);
      }

      if (rightHasComma || rightHasDash) {
        i = afterRightPunctIdx;
      } else if (rightFirst === undefined) {
        i = tokens.length;
      } else {
        i = afterFillerSpaceEnd;
      }
      continue;
    }

    // --- Case 4: Mid-sentence filler ---

    // 4e: Ellipsis involved
    if (leftIsEllipsis) {
      const nextIdx = rightHasPause ? afterRightPunctIdx : afterFillerSpaceEnd;
      out.push({ kind: 'space', raw: ' ' });
      i = nextIdx;
      continue;
    }
    if (rightHasEllipsis) {
      if (leftIsComma || leftIsDash) {
        out.pop();
        popTrailingSpaces(out);
      }
      i = afterFillerSpaceEnd;
      continue;
    }

    // 4f: Dash / cut-off hyphen involved
    if (rightHasAttachedCutoffHyphen && !leftIsDash) {
      if (leftIsComma) {
        out.pop();
        popTrailingSpaces(out);
      }
      const prevContent = out[out.length - 1];
      if (needsSpaceBetween(prevContent, afterRight)) {
        out.push({ kind: 'space', raw: ' ' });
      }
      pendingFillerGap = true;
      i = afterRightPunctIdx;
      continue;
    }
    if (leftIsDash && rightHasDash) {
      out.pop();
      popTrailingSpaces(out);
      const prevContent = out[out.length - 1];
      if (needsSpaceBetween(prevContent, afterRight)) {
        out.push({ kind: 'space', raw: ' ' });
      }
      pendingFillerGap = true;
      i = afterRightPunctIdx;
      continue;
    }
    if (leftIsDash) {
      const nextIdx = rightHasComma ? afterRightPunctIdx : afterFillerSpaceEnd;
      if (leftSpaces.length > 0) {
        out.push({ kind: 'space', raw: ' ' });
      }
      i = nextIdx;
      continue;
    }
    if (rightHasDash) {
      if (leftIsComma) {
        out.pop();
        popTrailingSpaces(out);
      }
      const hasSpaceBeforeDash = afterFillerSpaceEnd > runEnd + 1;
      if (hasSpaceBeforeDash || leftSpaces.length > 0) {
        out.push({ kind: 'space', raw: ' ' });
      }
      i = afterFillerSpaceEnd;
      continue;
    }

    // 4a-4d: Commas or bare spaces around mid-sentence filler
    if (leftIsComma && rightHasComma) {
      const commaTok = out.pop()!;
      popTrailingSpaces(out);
      const prevContent = out[out.length - 1];
      if (isLeftSentenceIntroWord) {
        out.push(commaTok);
        if (!isCjkComma(commaTok)) {
          out.push({ kind: 'space', raw: ' ' });
        }
      } else if (isCjkComma(commaTok) && isCjkToken(prevContent) && isCjkToken(afterRight)) {
        out.push(commaTok);
      } else {
        if (needsSpaceBetween(prevContent, afterRight)) {
          out.push({ kind: 'space', raw: ' ' });
        }
        pendingFillerGap = true;
      }
      i = afterRightPunctIdx;
      continue;
    }

    if (leftIsComma) {
      const commaTok = out.pop()!;
      popTrailingSpaces(out);
      const prevContent = out[out.length - 1];
      if (isLeftSentenceIntroWord) {
        out.push(commaTok);
        if (!isCjkComma(commaTok)) {
          out.push({ kind: 'space', raw: ' ' });
        }
      } else {
        if (needsSpaceBetween(prevContent, rightFirst)) {
          out.push({ kind: 'space', raw: ' ' });
        }
        pendingFillerGap = true;
      }
      i = afterFillerSpaceEnd;
      continue;
    }

    if (rightHasComma) {
      const commaTok = rightFirst!;
      if (isLeftSentenceIntroWord) {
        out.push(commaTok);
        if (!isCjkComma(commaTok)) {
          out.push({ kind: 'space', raw: ' ' });
        }
      } else {
        if (needsSpaceBetween(leftTok, afterRight)) {
          out.push({ kind: 'space', raw: ' ' });
        }
        pendingFillerGap = true;
      }
      i = afterRightPunctIdx;
      continue;
    }

    // Bare filler between two words: "the uh sound"
    if (needsSpaceBetween(leftTok, rightFirst)) {
      out.push({ kind: 'space', raw: ' ' });
    }
    pendingFillerGap = true;
    i = afterFillerSpaceEnd;
  }

  return out.map((t) => t.raw).join('');
}
