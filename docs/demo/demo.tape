# The terminal demo (v0.26.0, REV-032.3): Decision Provenance in one encrypted file.
#
# Re-record with the `demo` workflow (.github/workflows/demo.yml), which
# builds this commit's mnemo and runs this tape with VHS from the
# repository root; commit its docs/img/demo.gif (RELEASING.md). Every
# command runs for real against a throwaway brain (docs/demo/setup.sh).

Output docs/img/demo.gif

Require mnemo

Set Shell "bash"
Set FontSize 20
Set Width 1400
Set Height 540
Set Padding 28
Set TypingSpeed 22ms
Set Theme { "name": "MNemo", "black": "#151A1D", "red": "#F27A7A", "green": "#2BB3A6", "yellow": "#F0A35A", "blue": "#8AB4FF", "magenta": "#C4A7FF", "cyan": "#6FD6CB", "white": "#E8EAED", "brightBlack": "#848C96", "brightRed": "#F27A7A", "brightGreen": "#6FD6CB", "brightYellow": "#E8C37A", "brightBlue": "#8AB4FF", "brightMagenta": "#C4A7FF", "brightCyan": "#6FD6CB", "brightWhite": "#FFFFFF", "background": "#0E1113", "foreground": "#E8EAED", "selection": "#252C31", "cursor": "#2BB3A6" }

Hide
Type "source docs/demo/setup.sh"
Enter
# The model download can take a while on a fresh runner.
Wait@180s /\$\s*$/
Show

# Beat 1 (0-4s): Claude Code supersedes v1 and confirms the new decision.
Type "# Claude Code: supersede & confirm decision"
Enter
Sleep 250ms
Type `mnemo remember team.mnemo --key decision.webhook-retry --ref file:src/webhooks.rs --confirm --text "Switch to exponential backoff; fixed 5s tripped Stripe 429s."`
Enter
Wait /\$\s*$/
Sleep 1.5s

# Beat 2 (4-10s): Cursor traces full decision lineage from the same file.
Type "# Cursor: trace why src/webhooks.rs works this way"
Enter
Sleep 250ms
Type `mnemo why team.mnemo file:src/webhooks.rs --budget 1200`
Enter
Wait /\$\s*$/
Sleep 3.5s

# Beat 3 (10-13s): Honest abstention on an unanchored file (never guesses).
Type "# Unanchored file: honest [Unknown], never guessed RAG"
Enter
Sleep 250ms
Type `mnemo why team.mnemo file:src/billing.rs`
Enter
Wait /\$\s*$/
Sleep 2.0s

# Beat 4 (13-16s): Zero plaintext proof on disk (AES-256-GCM).
Type "# Encrypted on disk (AES-256-GCM): zero plaintext"
Enter
Sleep 250ms
Type `grep -c "Stripe 429" team.mnemo`
Enter
Wait /\$\s*$/
Sleep 3.0s
