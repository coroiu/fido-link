---
name: ux-copy
description: Rules for writing user-facing text. Use whenever you write or edit UI labels, help text, error or status messages, setup text, or release notes. Also use when asked to make a string clearer or shorter.
---

# ux-copy

Write for the person using the product. They're reading a screen, a page or a release note. They want to know what happened, what changed for them, or what to do next. They don't care how the code works.

Fill in here: the product word, the surfaces (screens, pages, docs) and any size limits.

You've got the facts from code, a ticket or a fact note. Don't add facts. Don't change what a sentence claims to make it flow.

## Rules

1. Lead with what the reader gets or must do. Cause and mechanism go in the commit message.
2. One idea per sentence. One fact per release note bullet. If "and" joins two outcomes, split it.
3. Say the plain thing. When a literal phrase exists, use it. No metaphor or flourish.
4. Cut any word that carries nothing. Read it aloud.
5. Use active voice with a subject. "The app restarts", not "is restarted".
6. Use the reader's word, not the code's. If a term has to stay, use it everywhere the same way.
7. Labels are short. Verbs when they act ("Update now"), nouns when they name ("History"). Sentence case. No cute labels.
8. Help text for a setting says what it does when on. Don't describe the off state.
9. Errors and warnings say what's wrong, then what to do. No blame, no "oops", no "we".
10. Don't claim a result you can't back. "Reliably", "improved" and "faster" need a number or a named symptom that went away.
11. Same word for the same thing across device, setup page, operator console and release notes.
12. Device text fits the space the layout gives it. If it doesn't fit, shorten the words. Don't abbreviate to a code.

Contractions are fine ("doesn't", "it's"). Existing copy mostly avoids them. Don't rewrite a string only to change that.

## Avoid

Each of these has a plain replacement. The list is short on purpose. Add to it only from a source or a measurement of our own text.

| Avoid | Use instead |
|---|---|
| Em dash | A full stop or a comma |
| "Not just X, but Y", "It's not X, it's Y" | Say Y |
| Three parallel items for rhythm when there are two or four real ones | The real items |
| seamless, robust, powerful, crucial, leverage, empower, streamline, transform | The specific benefit |
| please, simply, just, oops, uh-oh, exclamation marks | Nothing |
| "We" in errors | The subject: the app, the page, the card |
| "Note that", "It's worth noting", "In summary", "Overall" | Nothing |
| Headers, bold or bullets inside a one-sentence message | A plain sentence |

When you remove one, write what the rule asks for. Swapping in a near-synonym ("seamless" to "smooth") keeps the problem.

## Examples

Setting help, describing the off state.
- Before: "Disable to stop the screen from dimming when idle."
- After: "Dims the screen after a period of inactivity."
- Why: Describes what it does when on. People infer the opposite.

Error, blame and no next step.
- Before: "Oops! We couldn't save your file. Please try again."
- After: "Can't save the file. Check there is free space."
- Why: Says what's wrong and what to do. No "oops", "we" or "please". Only give the next step if the code can act on it.

Release note, mechanism leading.
- Before: "The sync worker no longer retries with a stale token after a clock jump."
- After: "Sync works after the device clock changes."
- Why: The benefit is the verb. Only write it if the code agrees.

## Self-check

Run on every draft, in order.

1. Count the facts in each sentence. More than one: split it.
2. Find the subject and verb. No subject: add one.
3. Search for each avoided pattern. Replace with the rule's positive form.
4. For each adjective ("reliable", "better"), name the symptom or number, or delete it.
5. Is there a word the reader wouldn't say aloud? Use the word on the screen or the box.
6. Do the facts still match the code? If you changed meaning to improve flow, revert.
7. Is it longer than the original? Only fine if the original was missing a needed fact.

## When you can't verify a fact

Don't guess. Keep the original claim or mark the string "needs a check" with the question: "Does X actually do Y?" A rewrite that sounds better and says something untrue is worse than the original.
