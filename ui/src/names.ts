/**
 * The name of an attached file, safe to show. Characters that change the direction of the
 * text can make `x<U+202E>gnp.exe` look like `xexe.png`, so each one becomes a visible mark.
 */
export const plainName = (name: string) => name.replace(/[\p{Bidi_Control}\p{Cc}\u2028\u2029]/gu, "\uFFFD");
