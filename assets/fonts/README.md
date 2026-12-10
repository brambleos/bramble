ui-regular.ttf and ui-bold.ttf are subsets of Inter (weights 400 and 600), SIL Open Font License 1.1, see Inter-OFL.txt.
mono-regular.ttf and mono-bold.ttf are subsets of DejaVu Sans Mono, see DejaVu-LICENSE.txt.
jetbrains-regular.ttf and jetbrains-bold.ttf are subsets of JetBrains Mono, SIL Open Font License 1.1, see JetBrainsMono-OFL.txt.
fira-regular.ttf and fira-bold.ttf are subsets of Fira Mono, SIL Open Font License 1.1, see FiraMono-OFL.txt.
courier-regular.ttf and courier-bold.ttf are subsets of Courier Prime, SIL Open Font License 1.1, see CourierPrime-OFL.txt.
The subsets keep U+0020-007E, U+00A0-00FF, U+2013-2014, U+2018-201D, U+2022, U+2026, U+2190-2193 and U+2500-25FF without hinting or layout tables (pyftsubset --no-hinting --layout-features=''). Characters a terminal font lacks are drawn from DejaVu Sans Mono.
scripts/addglyphs.py then adds the Polish letters (ą ć ę ł ń ś ź ż and their capitals) the euro sign and a tick (✓, for pkg list) to every subset, built from each font's own letters, accents and strokes, so the Polish and British keyboard layouts show what they type.
