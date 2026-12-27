export interface ParsedBatchKeyItem {
  name?: string;
  secret: string;
}

export interface ParsedBatchKeys {
  items: ParsedBatchKeyItem[];
  duplicateCount: number;
}

function stripOuterQuotes(raw: string): string {
  const trimmed = raw.trim();
  if (
    trimmed.length >= 2 &&
    ((trimmed.startsWith('"') && trimmed.endsWith('"')) ||
      (trimmed.startsWith("'") && trimmed.endsWith("'")))
  ) {
    return trimmed.slice(1, -1).trim();
  }
  return trimmed;
}

function normalizeSecret(raw: string): string {
  let value = stripOuterQuotes(raw);
  if (/^bearer\s+/i.test(value)) {
    value = value.replace(/^bearer\s+/i, "").trim();
  }
  return stripOuterQuotes(value);
}

function parseNamedLine(line: string): ParsedBatchKeyItem | null {
  // Explicit tab or pipe separator: `name\tsecret` or `name | secret`
  const tabIndex = line.indexOf("\t");
  if (tabIndex > 0) {
    const name = stripOuterQuotes(line.slice(0, tabIndex));
    const secret = normalizeSecret(line.slice(tabIndex + 1));
    if (name && secret) return { name, secret };
  }

  const pipeMatch = /^([^|]+?)\s*\|\s*(.+)$/.exec(line);
  if (pipeMatch) {
    const name = stripOuterQuotes(pipeMatch[1]);
    const secret = normalizeSecret(pipeMatch[2]);
    if (name && secret) return { name, secret };
  }

  // Colon with space: `Main Key: sk-...` (avoids splitting URLs or raw tokens)
  const colonMatch = /^([^:\s][^:]*?):\s+(.+)$/.exec(line);
  if (colonMatch) {
    const name = stripOuterQuotes(colonMatch[1]);
    const secret = normalizeSecret(colonMatch[2]);
    if (name && secret && !/^https?$/i.test(name)) return { name, secret };
  }

  // Equals assignment: `key_name=sk-...` (ignore base64 padding trailing `=`)
  const eqIndex = line.indexOf("=");
  if (eqIndex > 0 && eqIndex < line.length - 1) {
    const left = stripOuterQuotes(line.slice(0, eqIndex));
    const right = normalizeSecret(line.slice(eqIndex + 1));
    if (left && right.length >= 6 && !/\s/.test(right)) {
      return { name: left, secret: right };
    }
  }

  return null;
}

/**
 * Parse multi-line or comma/semicolon-separated API keys for batch import.
 * Supports optional `name: secret`, `name=secret`, `name\tsecret`, `name | secret`,
 * strips optional `Bearer ` prefixes and quotes, ignores `#`/`//` comment lines,
 * and deduplicates identical secrets within the input.
 */
export function parseBatchKeyInput(text: string): ParsedBatchKeys {
  const items: ParsedBatchKeyItem[] = [];
  const seen = new Set<string>();
  let duplicateCount = 0;

  const pushItem = (candidate: ParsedBatchKeyItem) => {
    const secret = normalizeSecret(candidate.secret);
    if (!secret) return;
    if (seen.has(secret)) {
      duplicateCount += 1;
      return;
    }
    seen.add(secret);
    const name = candidate.name?.trim();
    items.push(name ? { name, secret } : { secret });
  };

  for (const rawLine of text.split(/\r\n|\n|\r/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#") || line.startsWith("//")) continue;

    const named = parseNamedLine(line);
    if (named) {
      pushItem(named);
      continue;
    }

    for (const part of line.split(/[,;]+/)) {
      const secret = normalizeSecret(part);
      if (secret) pushItem({ secret });
    }
  }

  return { items, duplicateCount };
}
