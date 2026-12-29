# Accessibility Statement for GitHedgehog

We are committed to making **GitHedgehog** usable and welcoming for as many developers as possible across Windows, Linux, and macOS.

## Current Accessibility Support (v0.2.0)

GitHedgehog currently provides the following built-in accessibility features:

- **WCAG AA / AAA Color Contrast**:
  - **Crisp Light Theme**: Primary text `#13223D` on `#FFFFFF` (`15.8:1` AAA), secondary text `#3B4D6B` on `#FFFFFF` (`8.4:1` AAA), muted text `#64748B` on `#FFFFFF` (`4.76:1` AA), primary buttons `#FFFFFF` on `#1D6FE8` (`4.66:1` AA).
  - **Midnight Dark Theme**: Primary text `#F1F5F9` on `#0F1724` (`16.5:1` AAA), secondary text `#CBD5E1` on `#0F1724` (`12.5:1` AAA), muted text `#8296B3` on `#0F1724` (`6.0:1` AA+).
- **One-Click Light / Dark Mode**: Instant theme switching in the top bar and Settings for users with light sensitivity or low-vision preferences.
- **Non-Color-Only Status Indicators**:
  - Diff views combine `+` / `-` line markers and line numbers with color highlights so additions and deletions remain distinguishable for color-vision deficiency.
  - Working-tree statuses and merge conflicts display explicit letter/text badges (`M`, `A`, `D`, `U`, `CONFLICTS`) alongside color cues.
- **Crisp HiDPI Scaling**: Native GPU vector rendering (DirectWrite, CoreText, FreeType) adapts cleanly to OS display scaling (100%–200%+).
- **Internationalization**: Built-in **English** and **Korean (한국어)** UI switching with OS locale auto-detection.
- **Accessible Documentation**: All README screenshots include descriptive `alt` text and clear heading hierarchy.

## Known Limitations & Roadmap

Because GitHedgehog is built on an early release of the GPU-accelerated **GPUI** framework (`0.3.x`), some assistive-technology capabilities are not yet complete:

- **Screen Readers (Windows UI Automation / macOS VoiceOver / Linux AT-SPI)**: Native OS accessibility-tree exposure in GPUI is still limited and under active upstream development.
- **Full Keyboard-Only Navigation**: Text inputs, search, terminal, and the Command Palette support keyboard interaction, while full `Tab` / arrow-key navigation across commit graph rows and sidebar tree items is planned for a future release.
- **Custom Font Size / Reduced Motion Settings**: Dedicated in-app font scaling controls are planned.

## Reporting Accessibility Barriers

If you encounter an accessibility issue or have a suggestion to improve GitHedgehog for assistive technologies, please open an issue at:
https://github.com/jsk41755/GitHedgehog/issues

Please include your operating system, assistive technology (if any), and the screen or workflow affected. Accessibility reports are prioritized alongside functional bugs.
