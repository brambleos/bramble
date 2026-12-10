const WORDS: &[(&str, &str)] = &[
    ("a", "ARROW"),
    ("l", "LEFTWARDS"),
    ("r", "RIGHTWARDS"),
    ("u", "UPWARDS"),
    ("d", "DOWNWARDS"),
    ("k", "BLACK"),
    ("w", "WHITE"),
    ("s", "SQUARE"),
    ("c", "CIRCLE"),
    ("t", "TRIANGLE"),
    ("n", "SIGN"),
    ("m", "MARK"),
    ("q", "QUOTATION"),
    ("x", "WITH"),
    ("o", "OPERATOR"),
    ("e", "EQUAL TO"),
    ("h", "HARPOON"),
    ("b", "BARB"),
    ("i", "INTEGRAL"),
    ("g", "GREATER-THAN"),
    ("v", "LESS-THAN"),
    ("y", "DOUBLE"),
    ("sm", "SMALL"),
    ("st", "STAR"),
    ("ast", "ASTERISK"),
    ("hv", "HEAVY"),
    ("qd", "QUADRANT"),
    ("bk", "BLOCK"),
    ("sub", "SUBSET OF"),
    ("sup", "SUPERSET OF"),
    ("ds", "DOUBLE-STRUCK CAPITAL"),
    ("sc", "SCRIPT"),
    ("bl", "BLACK-LETTER CAPITAL"),
    ("up", "UP-POINTING"),
    ("dn", "DOWN-POINTING"),
    ("lp", "LEFT-POINTING"),
    ("rp", "RIGHT-POINTING"),
    ("tsa", "TEARDROP-SPOKED ASTERISK"),
    ("pt", "POINTED"),
    ("fl", "FLORETTE"),
    ("cc", "CURRENCY"),
];

const TABLE: &[(u32, &str)] = &[
    (0x21, "EXCLAMATION m|q m|NUMBER n|DOLLAR n|PERCENT n|AMPERSAND|APOSTROPHE|LEFT PARENTHESIS|RIGHT PARENTHESIS|ast|PLUS n|COMMA|HYPHEN-MINUS|FULL STOP|SOLIDUS"),
    (0x3A, "COLON|SEMICOLON|v n|EQUALS n|g n|QUESTION m|COMMERCIAL AT"),
    (0x5B, "LEFT s BRACKET|REVERSE SOLIDUS|RIGHT s BRACKET|CIRCUMFLEX ACCENT|LOW LINE|GRAVE ACCENT"),
    (0x7B, "LEFT CURLY BRACKET|VERTICAL LINE|RIGHT CURLY BRACKET|TILDE"),
    (
        0xA0,
        "NO-BREAK SPACE|INVERTED EXCLAMATION m|CENT n|POUND n|cc n|YEN n|BROKEN BAR|SECTION n|DIAERESIS|COPYRIGHT n|FEMININE ORDINAL INDICATOR|\
         LEFT-POINTING DOUBLE ANGLE q m|NOT n|SOFT HYPHEN|REGISTERED n|MACRON|DEGREE n|PLUS-MINUS n|SUPERSCRIPT TWO|SUPERSCRIPT THREE|ACUTE ACCENT|\
         MICRO n|PILCROW n|MIDDLE DOT|CEDILLA|SUPERSCRIPT ONE|MASCULINE ORDINAL INDICATOR|RIGHT-POINTING DOUBLE ANGLE q m|VULGAR FRACTION ONE QUARTER|\
         VULGAR FRACTION ONE HALF|VULGAR FRACTION THREE QUARTERS|INVERTED QUESTION m",
    ),
    (0x384, "GREEK TONOS|GREEK DIALYTIKA TONOS|GREEK CAPITAL LETTER ALPHA x TONOS|GREEK ANO TELEIA|GREEK CAPITAL LETTER EPSILON x TONOS|GREEK CAPITAL LETTER ETA x TONOS|GREEK CAPITAL LETTER IOTA x TONOS||GREEK CAPITAL LETTER OMICRON x TONOS||GREEK CAPITAL LETTER UPSILON x TONOS|GREEK CAPITAL LETTER OMEGA x TONOS|GREEK sm LETTER IOTA x DIALYTIKA AND TONOS"),
    (0x3AA, "GREEK CAPITAL LETTER IOTA x DIALYTIKA|GREEK CAPITAL LETTER UPSILON x DIALYTIKA|GREEK sm LETTER ALPHA x TONOS|GREEK sm LETTER EPSILON x TONOS|GREEK sm LETTER ETA x TONOS|GREEK sm LETTER IOTA x TONOS|GREEK sm LETTER UPSILON x DIALYTIKA AND TONOS"),
    (0x3CA, "GREEK sm LETTER IOTA x DIALYTIKA|GREEK sm LETTER UPSILON x DIALYTIKA|GREEK sm LETTER OMICRON x TONOS|GREEK sm LETTER UPSILON x TONOS|GREEK sm LETTER OMEGA x TONOS"),
    (0x490, "CYRILLIC CAPITAL LETTER GHE x UPTURN|CYRILLIC sm LETTER GHE x UPTURN"),
    (
        0x2010,
        "HYPHEN|NON-BREAKING HYPHEN|FIGURE DASH|EN DASH|EM DASH|HORIZONTAL BAR|y VERTICAL LINE|y LOW LINE|LEFT SINGLE q m|RIGHT SINGLE q m|\
         SINGLE LOW-9 q m|SINGLE HIGH-REVERSED-9 q m|LEFT y q m|RIGHT y q m|y LOW-9 q m|y HIGH-REVERSED-9 q m|DAGGER|y DAGGER|BULLET|\
         TRIANGULAR BULLET|ONE DOT LEADER|TWO DOT LEADER|HORIZONTAL ELLIPSIS|HYPHENATION POINT",
    ),
    (
        0x2030,
        "PER MILLE n|PER TEN THOUSAND n|PRIME|y PRIME|TRIPLE PRIME|REVERSED PRIME|REVERSED y PRIME|REVERSED TRIPLE PRIME|CARET|\
         SINGLE lp ANGLE q m|SINGLE rp ANGLE q m|REFERENCE m|y EXCLAMATION m|INTERROBANG|OVERLINE|UNDERTIE|CHARACTER TIE|CARET INSERTION POINT|\
         ASTERISM|HYPHEN BULLET|FRACTION SLASH|LEFT s BRACKET x QUILL|RIGHT s BRACKET x QUILL|y QUESTION m|QUESTION EXCLAMATION m|\
         EXCLAMATION QUESTION m|TIRONIAN n ET|REVERSED PILCROW n|k LEFTWARDS BULLET|k RIGHTWARDS BULLET|LOW ast|REVERSED SEMICOLON|CLOSE UP|\
         TWO ASTERISKS ALIGNED VERTICALLY|COMMERCIAL MINUS n|SWUNG DASH|INVERTED UNDERTIE|FLOWER PUNCTUATION m|THREE DOT PUNCTUATION|\
         QUADRUPLE PRIME|FOUR DOT PUNCTUATION|FIVE DOT PUNCTUATION|TWO DOT PUNCTUATION|FOUR DOT m|DOTTED CROSS|TRICOLON|VERTICAL FOUR DOTS",
    ),
    (
        0x20A0,
        "EURO-cc n|COLON n|CRUZEIRO n|FRENCH FRANC n|LIRA n|MILL n|NAIRA n|PESETA n|RUPEE n|WON n|NEW SHEQEL n|DONG n|EURO n|KIP n|TUGRIK n|\
         DRACHMA n|GERMAN PENNY n|PESO n|GUARANI n|AUSTRAL n|HRYVNIA n|CEDI n|LIVRE TOURNOIS n|SPESMILO n|TENGE n|INDIAN RUPEE n|TURKISH LIRA n|\
         NORDIC m n|MANAT n|RUBLE n|LARI n|BITCOIN n|SOM n",
    ),
    (
        0x2100,
        "ACCOUNT OF|ADDRESSED TO THE SUBJECT|ds C|DEGREE CELSIUS|CENTRE LINE SYMBOL|CARE OF|CADA UNA|EULER CONSTANT|SCRUPLE|DEGREE FAHRENHEIT|\
         sc sm G|sc CAPITAL H|bl H|ds H|PLANCK CONSTANT|PLANCK CONSTANT OVER TWO PI|sc CAPITAL I|bl I|sc CAPITAL L|sc sm L|L B BAR SYMBOL|ds N|\
         NUMERO n|SOUND RECORDING COPYRIGHT|sc CAPITAL P|ds P|ds Q|sc CAPITAL R|bl R|ds R|PRESCRIPTION TAKE|RESPONSE|SERVICE m|TELEPHONE n|\
         TRADE m n|VERSICLE|ds Z|OUNCE n|OHM n|INVERTED OHM n|bl Z|TURNED GREEK sm LETTER IOTA|KELVIN n|ANGSTROM n|sc CAPITAL B|bl C|\
         ESTIMATED SYMBOL|sc sm E|sc CAPITAL E|sc CAPITAL F|TURNED CAPITAL F|sc CAPITAL M|sc sm O|ALEF SYMBOL|BET SYMBOL|GIMEL SYMBOL|DALET SYMBOL|\
         INFORMATION SOURCE",
    ),
    (
        0x2190,
        "l a|u a|r a|d a|LEFT RIGHT a|UP DOWN a|NORTH WEST a|NORTH EAST a|SOUTH EAST a|SOUTH WEST a|l a x STROKE|r a x STROKE|l WAVE a|r WAVE a|\
         l TWO HEADED a|u TWO HEADED a|r TWO HEADED a|d TWO HEADED a|l a x TAIL|r a x TAIL|l a FROM BAR|u a FROM BAR|r a FROM BAR|d a FROM BAR|\
         UP DOWN a x BASE|l a x HOOK|r a x HOOK|l a x LOOP|r a x LOOP|LEFT RIGHT WAVE a|LEFT RIGHT a x STROKE|d ZIGZAG a|u a x TIP LEFTWARDS|\
         u a x TIP RIGHTWARDS|d a x TIP LEFTWARDS|d a x TIP RIGHTWARDS|r a x CORNER DOWNWARDS|d a x CORNER LEFTWARDS|ANTICLOCKWISE TOP SEMICIRCLE a|\
         CLOCKWISE TOP SEMICIRCLE a|NORTH WEST a TO LONG BAR|l a TO BAR OVER r a TO BAR|ANTICLOCKWISE OPEN c a|CLOCKWISE OPEN c a|l h x b UPWARDS|\
         l h x b DOWNWARDS|u h x b RIGHTWARDS|u h x b LEFTWARDS|r h x b UPWARDS|r h x b DOWNWARDS|d h x b RIGHTWARDS|d h x b LEFTWARDS|\
         r a OVER l a|u a LEFTWARDS OF d a|l a OVER r a|l PAIRED ARROWS|u PAIRED ARROWS|r PAIRED ARROWS|d PAIRED ARROWS|l h OVER r h|r h OVER l h|\
         l y a x STROKE|LEFT RIGHT y a x STROKE|r y a x STROKE|l y a|u y a|r y a|d y a|LEFT RIGHT y a|UP DOWN y a|NORTH WEST y a|NORTH EAST y a|\
         SOUTH EAST y a|SOUTH WEST y a|l TRIPLE a|r TRIPLE a|l SQUIGGLE a|r SQUIGGLE a|u a x y STROKE|d a x y STROKE|l DASHED a|u DASHED a|\
         r DASHED a|d DASHED a|l a TO BAR|r a TO BAR|l w a|u w a|r w a|d w a|u w a FROM BAR|u w a ON PEDESTAL|u w a ON PEDESTAL x HORIZONTAL BAR|\
         u w a ON PEDESTAL x VERTICAL BAR|u w y a|u w y a ON PEDESTAL|r w a FROM WALL|NORTH WEST a TO CORNER|SOUTH EAST a TO CORNER|UP DOWN w a|\
         RIGHT a x sm c|d a LEFTWARDS OF u a|THREE RIGHTWARDS ARROWS|l a x VERTICAL STROKE|r a x VERTICAL STROKE|LEFT RIGHT a x VERTICAL STROKE|\
         l a x y VERTICAL STROKE|r a x y VERTICAL STROKE|LEFT RIGHT a x y VERTICAL STROKE|l OPEN-HEADED a|r OPEN-HEADED a|LEFT RIGHT OPEN-HEADED a",
    ),
    (
        0x2200,
        "FOR ALL|COMPLEMENT|PARTIAL DIFFERENTIAL|THERE EXISTS|THERE DOES NOT EXIST|EMPTY SET|INCREMENT|NABLA|ELEMENT OF|NOT AN ELEMENT OF|\
         sm ELEMENT OF|CONTAINS AS MEMBER|DOES NOT CONTAIN AS MEMBER|sm CONTAINS AS MEMBER|END OF PROOF|N-ARY PRODUCT|N-ARY COPRODUCT|\
         N-ARY SUMMATION|MINUS n|MINUS-OR-PLUS n|DOT PLUS|DIVISION SLASH|SET MINUS|ast o|RING o|BULLET o|s ROOT|CUBE ROOT|FOURTH ROOT|\
         PROPORTIONAL TO|INFINITY|RIGHT ANGLE|ANGLE|MEASURED ANGLE|SPHERICAL ANGLE|DIVIDES|DOES NOT DIVIDE|PARALLEL TO|NOT PARALLEL TO|\
         LOGICAL AND|LOGICAL OR|INTERSECTION|UNION|i|y i|TRIPLE i|CONTOUR i|SURFACE i|VOLUME i|CLOCKWISE i|CLOCKWISE CONTOUR i|\
         ANTICLOCKWISE CONTOUR i|THEREFORE|BECAUSE|RATIO|PROPORTION|DOT MINUS|EXCESS|GEOMETRIC PROPORTION|HOMOTHETIC|TILDE o|REVERSED TILDE|\
         INVERTED LAZY S|SINE WAVE|WREATH PRODUCT|NOT TILDE|MINUS TILDE|ASYMPTOTICALLY e|NOT ASYMPTOTICALLY e|APPROXIMATELY e|\
         APPROXIMATELY BUT NOT ACTUALLY e|NEITHER APPROXIMATELY NOR ACTUALLY e|ALMOST e|NOT ALMOST e|ALMOST EQUAL OR e|TRIPLE TILDE|ALL e|\
         EQUIVALENT TO|GEOMETRICALLY EQUIVALENT TO|DIFFERENCE BETWEEN|APPROACHES THE LIMIT|GEOMETRICALLY e|APPROXIMATELY e OR THE IMAGE OF|\
         IMAGE OF OR APPROXIMATELY e|COLON EQUALS|EQUALS COLON|RING IN e|RING e|CORRESPONDS TO|ESTIMATES|EQUIANGULAR TO|st EQUALS|DELTA e|\
         e BY DEFINITION|MEASURED BY|QUESTIONED e|NOT e|IDENTICAL TO|NOT IDENTICAL TO|STRICTLY EQUIVALENT TO|v OR e|g OR e|v OVER e|g OVER e|\
         v BUT NOT e|g BUT NOT e|MUCH v|MUCH g|BETWEEN|NOT EQUIVALENT TO|NOT v|NOT g|NEITHER v NOR e|NEITHER g NOR e|v OR EQUIVALENT TO|\
         g OR EQUIVALENT TO|NEITHER v NOR EQUIVALENT TO|NEITHER g NOR EQUIVALENT TO|v OR g|g OR v|NEITHER v NOR g|NEITHER g NOR v|PRECEDES|\
         SUCCEEDS|PRECEDES OR e|SUCCEEDS OR e|PRECEDES OR EQUIVALENT TO|SUCCEEDS OR EQUIVALENT TO|DOES NOT PRECEDE|DOES NOT SUCCEED|sub|sup|\
         NOT A sub|NOT A sup|sub OR e|sup OR e|NEITHER A sub NOR e|NEITHER A sup NOR e|sub x NOT e|sup x NOT e|MULTISET|MULTISET MULTIPLICATION|\
         MULTISET UNION|s IMAGE OF|s ORIGINAL OF|s IMAGE OF OR e|s ORIGINAL OF OR e|s CAP|s CUP|CIRCLED PLUS|CIRCLED MINUS|CIRCLED TIMES|\
         CIRCLED DIVISION SLASH|CIRCLED DOT o|CIRCLED RING o|CIRCLED ast o|CIRCLED EQUALS|CIRCLED DASH|SQUARED PLUS|SQUARED MINUS|SQUARED TIMES|\
         SQUARED DOT o|RIGHT TACK|LEFT TACK|DOWN TACK|UP TACK",
    ),
    (0x22C0, "N-ARY LOGICAL AND|N-ARY LOGICAL OR|N-ARY INTERSECTION|N-ARY UNION|DIAMOND o|DOT o|st o|DIVISION TIMES|BOWTIE"),
    (0x22EE, "VERTICAL ELLIPSIS|MIDLINE HORIZONTAL ELLIPSIS|UP RIGHT DIAGONAL ELLIPSIS|DOWN RIGHT DIAGONAL ELLIPSIS"),
    (
        0x2300,
        "DIAMETER n|ELECTRIC a|HOUSE|UP ARROWHEAD|DOWN ARROWHEAD|PROJECTIVE|PERSPECTIVE|WAVY LINE|LEFT CEILING|RIGHT CEILING|LEFT FLOOR|RIGHT FLOOR|\
         BOTTOM RIGHT CROP|BOTTOM LEFT CROP|TOP RIGHT CROP|TOP LEFT CROP|REVERSED NOT n|s LOZENGE|ARC|SEGMENT|SECTOR|TELEPHONE RECORDER|\
         POSITION INDICATOR|VIEWDATA s|PLACE OF INTEREST n|TURNED NOT n|WATCH|HOURGLASS|TOP LEFT CORNER|TOP RIGHT CORNER|BOTTOM LEFT CORNER|\
         BOTTOM RIGHT CORNER|TOP HALF i|BOTTOM HALF i|FROWN|SMILE|UP ARROWHEAD BETWEEN TWO HORIZONTAL BARS|OPTION KEY|ERASE TO THE RIGHT|\
         X IN A RECTANGLE BOX|KEYBOARD|lp ANGLE BRACKET|rp ANGLE BRACKET|ERASE TO THE LEFT",
    ),
    (0x238B, "BROKEN c x NORTHWEST a"),
    (0x23CE, "RETURN SYMBOL|EJECT SYMBOL"),
    (
        0x23E9,
        "k rp y t|k lp y t|k up y t|k dn y t|k rp y t x VERTICAL BAR|k lp y t x VERTICAL BAR|k rp t x y VERTICAL BAR|ALARM CLOCK|STOPWATCH|\
         TIMER CLOCK|HOURGLASS x FLOWING SAND|||||y VERTICAL BAR|k s FOR STOP|k c FOR RECORD",
    ),
    (
        0x2580,
        "UPPER HALF bk|LOWER ONE EIGHTH bk|LOWER ONE QUARTER bk|LOWER THREE EIGHTHS bk|LOWER HALF bk|LOWER FIVE EIGHTHS bk|LOWER THREE QUARTERS bk|\
         LOWER SEVEN EIGHTHS bk|FULL bk|LEFT SEVEN EIGHTHS bk|LEFT THREE QUARTERS bk|LEFT FIVE EIGHTHS bk|LEFT HALF bk|LEFT THREE EIGHTHS bk|\
         LEFT ONE QUARTER bk|LEFT ONE EIGHTH bk|RIGHT HALF bk|LIGHT SHADE|MEDIUM SHADE|DARK SHADE|UPPER ONE EIGHTH bk|RIGHT ONE EIGHTH bk|\
         qd LOWER LEFT|qd LOWER RIGHT|qd UPPER LEFT|qd UPPER LEFT AND LOWER LEFT AND LOWER RIGHT|qd UPPER LEFT AND LOWER RIGHT|\
         qd UPPER LEFT AND UPPER RIGHT AND LOWER LEFT|qd UPPER LEFT AND UPPER RIGHT AND LOWER RIGHT|qd UPPER RIGHT|qd UPPER RIGHT AND LOWER LEFT|\
         qd UPPER RIGHT AND LOWER LEFT AND LOWER RIGHT",
    ),
    (
        0x25A0,
        "k s|w s|w s x ROUNDED CORNERS|w s CONTAINING k sm s|s x HORIZONTAL FILL|s x VERTICAL FILL|s x ORTHOGONAL CROSSHATCH FILL|\
         s x UPPER LEFT TO LOWER RIGHT FILL|s x UPPER RIGHT TO LOWER LEFT FILL|s x DIAGONAL CROSSHATCH FILL|k sm s|w sm s|k RECTANGLE|w RECTANGLE|\
         k VERTICAL RECTANGLE|w VERTICAL RECTANGLE|k PARALLELOGRAM|w PARALLELOGRAM|k up t|w up t|k up sm t|w up sm t|k rp t|w rp t|k rp sm t|\
         w rp sm t|k rp POINTER|w rp POINTER|k dn t|w dn t|k dn sm t|w dn sm t|k lp t|w lp t|k lp sm t|w lp sm t|k lp POINTER|w lp POINTER|\
         k DIAMOND|w DIAMOND|w DIAMOND CONTAINING k sm DIAMOND|FISHEYE|LOZENGE|w c|DOTTED c|c x VERTICAL FILL|BULLSEYE|k c|c x LEFT HALF k|\
         c x RIGHT HALF k|c x LOWER HALF k|c x UPPER HALF k|c x UPPER RIGHT qd k|c x ALL BUT UPPER LEFT qd k|LEFT HALF k c|RIGHT HALF k c|\
         INVERSE BULLET|INVERSE w c|UPPER HALF INVERSE w c|LOWER HALF INVERSE w c|UPPER LEFT qd CIRCULAR ARC|UPPER RIGHT qd CIRCULAR ARC|\
         LOWER RIGHT qd CIRCULAR ARC|LOWER LEFT qd CIRCULAR ARC|UPPER HALF c|LOWER HALF c|k LOWER RIGHT t|k LOWER LEFT t|k UPPER LEFT t|\
         k UPPER RIGHT t|w BULLET|s x LEFT HALF k|s x RIGHT HALF k|s x UPPER LEFT DIAGONAL HALF k|s x LOWER RIGHT DIAGONAL HALF k|\
         w s x VERTICAL BISECTING LINE|w up t x DOT|up t x LEFT HALF k|up t x RIGHT HALF k|LARGE c|w s x UPPER LEFT qd|w s x LOWER LEFT qd|\
         w s x LOWER RIGHT qd|w s x UPPER RIGHT qd|w c x UPPER LEFT qd|w c x LOWER LEFT qd|w c x LOWER RIGHT qd|w c x UPPER RIGHT qd|\
         UPPER LEFT t|UPPER RIGHT t|LOWER LEFT t|w MEDIUM s|k MEDIUM s|w MEDIUM sm s|k MEDIUM sm s|LOWER RIGHT t",
    ),
    (
        0x2600,
        "k SUN x RAYS|CLOUD|UMBRELLA|SNOWMAN|COMET|k st|w st|LIGHTNING|THUNDERSTORM|SUN|ASCENDING NODE|DESCENDING NODE|CONJUNCTION|OPPOSITION|\
         k TELEPHONE|w TELEPHONE|BALLOT BOX|BALLOT BOX x CHECK|BALLOT BOX x X|SALTIRE|UMBRELLA x RAIN DROPS|HOT BEVERAGE",
    ),
    (0x261D, "w UP POINTING INDEX"),
    (0x2620, "SKULL AND CROSSBONES"),
    (0x2622, "RADIOACTIVE n|BIOHAZARD n"),
    (0x262E, "PEACE SYMBOL|YIN YANG"),
    (0x2639, "w FROWNING FACE|w SMILING FACE|k SMILING FACE|w SUN x RAYS"),
    (0x2640, "FEMALE n||MALE n"),
    (
        0x2660,
        "k SPADE SUIT|w HEART SUIT|w DIAMOND SUIT|k CLUB SUIT|w SPADE SUIT|k HEART SUIT|k DIAMOND SUIT|w CLUB SUIT|HOT SPRINGS|QUARTER NOTE|\
         EIGHTH NOTE|BEAMED EIGHTH NOTES|BEAMED SIXTEENTH NOTES|MUSIC FLAT n|MUSIC NATURAL n|MUSIC SHARP n",
    ),
    (0x267B, "k UNIVERSAL RECYCLING SYMBOL"),
    (0x267F, "WHEELCHAIR SYMBOL"),
    (0x26A0, "WARNING n|HIGH VOLTAGE n"),
    (0x26AA, "MEDIUM w c|MEDIUM k c"),
    (0x26BD, "SOCCER BALL|BASEBALL"),
    (0x26C4, "SNOWMAN WITHOUT SNOW|SUN BEHIND CLOUD"),
    (0x26D4, "NO ENTRY"),
    (0x26EA, "CHURCH"),
    (0x26F5, "SAILBOAT"),
    (0x26FA, "TENT"),
    (0x26FD, "FUEL PUMP"),
    (
        0x2701,
        "UPPER BLADE SCISSORS|k SCISSORS|LOWER BLADE SCISSORS|w SCISSORS|w hv CHECK m|TELEPHONE LOCATION n|TAPE DRIVE|AIRPLANE|ENVELOPE|\
         RAISED FIST|RAISED HAND|VICTORY HAND|WRITING HAND|LOWER RIGHT PENCIL|PENCIL|UPPER RIGHT PENCIL|w NIB|k NIB|CHECK m|hv CHECK m|\
         MULTIPLICATION X|hv MULTIPLICATION X|BALLOT X|hv BALLOT X|OUTLINED GREEK CROSS|hv GREEK CROSS|OPEN CENTRE CROSS|hv OPEN CENTRE CROSS|\
         LATIN CROSS|SHADOWED w LATIN CROSS|OUTLINED LATIN CROSS|MALTESE CROSS|st OF DAVID|FOUR tsa|FOUR BALLOON-SPOKED ASTERISK|\
         hv FOUR BALLOON-SPOKED ASTERISK|FOUR CLUB-SPOKED ASTERISK|k FOUR pt st|w FOUR pt st|SPARKLES|STRESS OUTLINED w st|CIRCLED w st|\
         OPEN CENTRE k st|k CENTRE w st|OUTLINED k st|hv OUTLINED k st|PINWHEEL st|SHADOWED w st|hv ast|OPEN CENTRE ast|EIGHT SPOKED ast|\
         EIGHT pt k st|EIGHT pt PINWHEEL st|SIX pt k st|EIGHT pt RECTILINEAR k st|hv EIGHT pt RECTILINEAR k st|TWELVE pt k st|\
         SIXTEEN pt ast|tsa|OPEN CENTRE tsa|hv tsa|SIX PETALLED k AND w fl|k fl|w fl|EIGHT PETALLED OUTLINED k fl|\
         CIRCLED OPEN CENTRE EIGHT pt st|hv TEARDROP-SPOKED PINWHEEL ast|SNOWFLAKE|TIGHT TRIFOLIATE SNOWFLAKE|hv CHEVRON SNOWFLAKE|SPARKLE|\
         hv SPARKLE|BALLOON-SPOKED ast|EIGHT TEARDROP-SPOKED PROPELLER ast|hv EIGHT TEARDROP-SPOKED PROPELLER ast|CROSS m||\
         NEGATIVE SQUARED CROSS m",
    ),
    (0x2753, "k QUESTION m ORNAMENT|w QUESTION m ORNAMENT|w EXCLAMATION m ORNAMENT||hv EXCLAMATION m SYMBOL"),
    (0x2763, "hv HEART EXCLAMATION m ORNAMENT|hv k HEART"),
    (0x2795, "hv PLUS n|hv MINUS n|hv DIVISION n"),
    (0x27A1, "k r a"),
    (0x27B0, "CURLY LOOP"),
    (0x27BF, "y CURLY LOOP"),
    (0x2B50, "w MEDIUM st"),
    (0x2B55, "hv LARGE c"),
    (
        0x1F600,
        "GRINNING FACE|GRINNING FACE x SMILING EYES|FACE x TEARS OF JOY|SMILING FACE x OPEN MOUTH|SMILING FACE x OPEN MOUTH AND SMILING EYES|\
         SMILING FACE x OPEN MOUTH AND COLD SWEAT|SMILING FACE x OPEN MOUTH AND TIGHTLY-CLOSED EYES|SMILING FACE x HALO|SMILING FACE x HORNS|\
         WINKING FACE|SMILING FACE x SMILING EYES|FACE SAVOURING DELICIOUS FOOD|RELIEVED FACE|SMILING FACE x HEART-SHAPED EYES|\
         SMILING FACE x SUNGLASSES|SMIRKING FACE|NEUTRAL FACE|EXPRESSIONLESS FACE|UNAMUSED FACE|FACE x COLD SWEAT|PENSIVE FACE|CONFUSED FACE|\
         CONFOUNDED FACE|KISSING FACE",
    ),
    (0x1F44D, "THUMBS UP n|THUMBS DOWN n"),
    (0x1F525, "FIRE"),
    (0x1F389, "PARTY POPPER"),
    (0x1F680, "ROCKET"),
];

const ALIASES: &[(u32, &str)] = &[
    (0x2318, "command cmd"),
    (0x2325, "option alt"),
    (0x2303, "control ctrl"),
    (0x21E7, "shift"),
    (0x21A9, "return enter"),
    (0x23CE, "return enter"),
    (0x232B, "delete backspace"),
    (0x2326, "forward delete"),
    (0x238B, "escape esc"),
    (0x2713, "tick done"),
    (0x2714, "tick done"),
    (0x2717, "cross"),
    (0x20AC, "euro"),
    (0xA3, "sterling"),
    (0xD7, "times multiply"),
    (0xF7, "divide"),
    (0xB0, "degrees"),
    (0x3C0, "pi"),
    (0xB7, "dot"),
    (0x2022, "dot"),
    (0x2026, "dots"),
    (0xA9, "copyright"),
    (0x2122, "trademark tm"),
    (0x40, "at"),
    (0x26, "and"),
    (0x7C, "pipe bar"),
    (0x2F, "slash"),
    (0x5C, "backslash"),
    (0x2E, "period dot"),
    (0x23, "hash"),
];

const DIGITS: [&str; 10] = ["ZERO", "ONE", "TWO", "THREE", "FOUR", "FIVE", "SIX", "SEVEN", "EIGHT", "NINE"];

const MARKS: &[(char, &str)] = &[
    ('g', "GRAVE"),
    ('a', "ACUTE"),
    ('c', "CIRCUMFLEX"),
    ('t', "TILDE"),
    ('d', "DIAERESIS"),
    ('r', "RING ABOVE"),
    ('e', "CEDILLA"),
    ('s', "STROKE"),
    ('m', "MACRON"),
    ('b', "BREVE"),
    ('o', "OGONEK"),
    ('D', "DOT ABOVE"),
    ('v', "CARON"),
    ('M', "MIDDLE DOT"),
    ('A', "DOUBLE ACUTE"),
];

const LATIN1: &str = "A.g A.a A.c A.t A.d A.r AE C.e E.g E.a E.c E.d I.g I.a I.c I.d ETH N.t O.g O.a O.c O.t O.d * O.s U.g U.a U.c U.d Y.a THORN";

const LATIN_A: &str = "A.m A.b A.o C.a C.c C.D C.v D.v D.s E.m E.b E.D E.o E.v G.c G.b G.D G.e H.c H.s I.t I.m I.b I.o ^I.D _DOTLESS-I ~IJ J.c K.e _KRA \
                       L.a L.e L.v L.M L.s N.a N.e N.v _N' ENG O.m O.b O.A ~OE R.a R.e R.v S.a S.c S.e S.v T.e T.v T.s U.t U.m U.b U.r U.A U.o \
                       W.c Y.c ^Y.d Z.a Z.D Z.v _LONG-S";

const GREEK: [&str; 25] = [
    "ALPHA", "BETA", "GAMMA", "DELTA", "EPSILON", "ZETA", "ETA", "THETA", "IOTA", "KAPPA", "LAMDA", "MU", "NU", "XI", "OMICRON", "PI", "RHO", "FINAL SIGMA",
    "SIGMA", "TAU", "UPSILON", "PHI", "CHI", "PSI", "OMEGA",
];

const CYRILLIC: [&str; 32] = [
    "A", "BE", "VE", "GHE", "DE", "IE", "ZHE", "ZE", "I", "SHORT I", "KA", "EL", "EM", "EN", "O", "PE", "ER", "ES", "TE", "U", "EF", "HA", "TSE", "CHE",
    "SHA", "SHCHA", "HARD SIGN", "YERU", "SOFT SIGN", "E", "YU", "YA",
];

const CYRILLIC_EXT: [&str; 16] = [
    "IE WITH GRAVE", "IO", "DJE", "GJE", "UKRAINIAN IE", "DZE", "BYELORUSSIAN-UKRAINIAN I", "YI", "JE", "LJE", "NJE", "TSHE", "KJE", "I WITH GRAVE",
    "SHORT U", "DZHE",
];

const ROMAN: [&str; 16] = [
    "ONE", "TWO", "THREE", "FOUR", "FIVE", "SIX", "SEVEN", "EIGHT", "NINE", "TEN", "ELEVEN", "TWELVE", "FIFTY", "ONE HUNDRED", "FIVE HUNDRED", "ONE THOUSAND",
];

const FRACTIONS: [&str; 16] = [
    "ONE SEVENTH", "ONE NINTH", "ONE TENTH", "ONE THIRD", "TWO THIRDS", "ONE FIFTH", "TWO FIFTHS", "THREE FIFTHS", "FOUR FIFTHS", "ONE SIXTH", "FIVE SIXTHS",
    "ONE EIGHTH", "THREE EIGHTHS", "FIVE EIGHTHS", "SEVEN EIGHTHS", "",
];

const SCRIPT_SIGNS: [&str; 5] = ["PLUS SIGN", "MINUS", "EQUALS SIGN", "LEFT PARENTHESIS", "RIGHT PARENTHESIS"];

const BOX: &str = "Lh Hh Lv Hv L3h H3h L3v H3v L4h H4h L4v H4v Ld&r dL&rH dH&rL Hd&r Ld&l dL&lH dH&lL Hd&l Lu&r uL&rH uH&rL Hu&r Lu&l uL&lH uH&lL Hu&l \
                   Lv&r vL&rH uH&rdL dH&ruL vH&rL dL&ruH uL&rdH Hv&r Lv&l vL&lH uH&ldL dH&luL vH&lL dL&luH uL&ldH Hv&l Ld&h lH&rdL rH&ldL dL&hH dH&hL \
                   rL&ldH lL&rdH Hd&h Lu&h lH&ruL rH&luL uL&hH uH&hL rL&luH lL&ruH Hu&h Lv&h lH&rvL rH&lvL vL&hH uH&dhL dH&uhL vH&hL luH&rdL ruH&ldL \
                   ldH&ruL rdH&luL dL&uhH uL&dhH rL&lvH lL&rvH Hv&h L2h H2h L2v H2v Dh Dv dS&rD dD&rS Dd&r dS&lD dD&lS Dd&l uS&rD uD&rS Du&r uS&lD \
                   uD&lS Du&l vS&rD vD&rS Dv&r vS&lD vD&lS Dv&l dS&hD dD&hS Dd&h uS&hD uD&hS Du&h vS&hD vD&hS Dv&h Lad&r Lad&l Lau&l Lau&r LxUrtWl \
                   LxUltWr Lxc Ll Lu Lr Ld Hl Hu Hr Hd Ll&Hr Lu&Hd Hl&Lr Hu&Ld";

const BOX_WORDS: &[(char, &str)] = &[
    ('L', "LIGHT"),
    ('H', "HEAVY"),
    ('D', "DOUBLE"),
    ('S', "SINGLE"),
    ('h', "HORIZONTAL"),
    ('v', "VERTICAL"),
    ('d', "DOWN"),
    ('u', "UP"),
    ('l', "LEFT"),
    ('r', "RIGHT"),
    ('&', "AND"),
    ('3', "TRIPLE DASH"),
    ('4', "QUADRUPLE DASH"),
    ('2', "DOUBLE DASH"),
    ('a', "ARC"),
    ('x', "DIAGONAL"),
    ('U', "UPPER"),
    ('W', "LOWER"),
    ('t', "TO"),
    ('c', "CROSS"),
];

const BLOCKS: &[(u32, u32, &str)] = &[
    (0x0000, 0x007F, "Basic Latin"),
    (0x0080, 0x00FF, "Latin-1 Supplement"),
    (0x0100, 0x017F, "Latin Extended-A"),
    (0x0180, 0x024F, "Latin Extended-B"),
    (0x0250, 0x02AF, "IPA Extensions"),
    (0x02B0, 0x02FF, "Spacing Modifier Letters"),
    (0x0300, 0x036F, "Combining Diacritical Marks"),
    (0x0370, 0x03FF, "Greek and Coptic"),
    (0x0400, 0x04FF, "Cyrillic"),
    (0x0500, 0x052F, "Cyrillic Supplement"),
    (0x0590, 0x05FF, "Hebrew"),
    (0x0600, 0x06FF, "Arabic"),
    (0x0E00, 0x0E7F, "Thai"),
    (0x1E00, 0x1EFF, "Latin Extended Additional"),
    (0x1F00, 0x1FFF, "Greek Extended"),
    (0x2000, 0x206F, "General Punctuation"),
    (0x2070, 0x209F, "Superscripts and Subscripts"),
    (0x20A0, 0x20CF, "Currency Symbols"),
    (0x20D0, 0x20FF, "Combining Marks for Symbols"),
    (0x2100, 0x214F, "Letterlike Symbols"),
    (0x2150, 0x218F, "Number Forms"),
    (0x2190, 0x21FF, "Arrows"),
    (0x2200, 0x22FF, "Mathematical Operators"),
    (0x2300, 0x23FF, "Miscellaneous Technical"),
    (0x2400, 0x243F, "Control Pictures"),
    (0x2460, 0x24FF, "Enclosed Alphanumerics"),
    (0x2500, 0x257F, "Box Drawing"),
    (0x2580, 0x259F, "Block Elements"),
    (0x25A0, 0x25FF, "Geometric Shapes"),
    (0x2600, 0x26FF, "Miscellaneous Symbols"),
    (0x2700, 0x27BF, "Dingbats"),
    (0x27C0, 0x27EF, "Miscellaneous Mathematical Symbols-A"),
    (0x27F0, 0x27FF, "Supplemental Arrows-A"),
    (0x2800, 0x28FF, "Braille Patterns"),
    (0x2900, 0x297F, "Supplemental Arrows-B"),
    (0x2980, 0x29FF, "Miscellaneous Mathematical Symbols-B"),
    (0x2A00, 0x2AFF, "Supplemental Mathematical Operators"),
    (0x2B00, 0x2BFF, "Miscellaneous Symbols and Arrows"),
    (0x2C60, 0x2C7F, "Latin Extended-C"),
    (0x2DE0, 0x2DFF, "Cyrillic Extended-A"),
    (0x2E00, 0x2E7F, "Supplemental Punctuation"),
    (0x3000, 0x303F, "CJK Symbols and Punctuation"),
    (0x3040, 0x309F, "Hiragana"),
    (0x30A0, 0x30FF, "Katakana"),
    (0x4E00, 0x9FFF, "CJK Unified Ideographs"),
    (0xA640, 0xA69F, "Cyrillic Extended-B"),
    (0xA720, 0xA7FF, "Latin Extended-D"),
    (0xAC00, 0xD7AF, "Hangul Syllables"),
    (0xE000, 0xF8FF, "Private Use Area"),
    (0xFB00, 0xFB4F, "Alphabetic Presentation Forms"),
    (0xFE70, 0xFEFF, "Arabic Presentation Forms-B"),
    (0xFF00, 0xFFEF, "Halfwidth and Fullwidth Forms"),
    (0x1D400, 0x1D7FF, "Mathematical Alphanumeric Symbols"),
    (0x1F000, 0x1F02F, "Mahjong Tiles"),
    (0x1F0A0, 0x1F0FF, "Playing Cards"),
    (0x1F300, 0x1F5FF, "Miscellaneous Symbols and Pictographs"),
    (0x1F600, 0x1F64F, "Emoticons"),
    (0x1F680, 0x1F6FF, "Transport and Map Symbols"),
    (0x1F800, 0x1F8FF, "Supplemental Arrows-C"),
    (0x1F900, 0x1F9FF, "Supplemental Symbols and Pictographs"),
    (0x1FA70, 0x1FAFF, "Symbols and Pictographs Extended-A"),
];

fn expand(words: &str) -> String {
    let mut out = String::new();
    for w in words.split(' ').filter(|w| !w.is_empty()) {
        if !out.is_empty() {
            out.push(' ');
        }
        let full = if w.bytes().all(|b| b.is_ascii_lowercase()) { WORDS.iter().find(|(k, _)| *k == w).map_or(w, |(_, v)| *v) } else { w };
        out.push_str(full);
    }
    out
}

fn from_table(cp: u32) -> Option<String> {
    for &(start, names) in TABLE {
        if cp < start {
            continue;
        }
        let at = (cp - start) as usize;
        if let Some(n) = names.split('|').nth(at) {
            let n = n.trim();
            return (!n.is_empty()).then(|| expand(n));
        }
    }
    None
}

fn latin_token(token: &str, capital: bool) -> String {
    let case = if capital { "CAPITAL" } else { "SMALL" };
    if let Some(rest) = token.strip_prefix('~') {
        return format!("LATIN {case} LIGATURE {rest}");
    }
    let (base, mark) = match token.split_once('.') {
        Some((b, m)) => (b, MARKS.iter().find(|(c, _)| m.starts_with(*c)).map(|(_, n)| *n)),
        None => (token, None),
    };
    let base = match base {
        "N'" => String::from("N PRECEDED BY APOSTROPHE"),
        b => b.replace('-', " "),
    };
    match mark {
        Some(m) => format!("LATIN {case} LETTER {base} WITH {m}"),
        None => format!("LATIN {case} LETTER {base}"),
    }
}

fn latin1(cp: u32) -> Option<String> {
    match cp {
        0xDF => return Some(String::from("LATIN SMALL LETTER SHARP S")),
        0xFF => return Some(String::from("LATIN SMALL LETTER Y WITH DIAERESIS")),
        0xD7 => return Some(String::from("MULTIPLICATION SIGN")),
        0xF7 => return Some(String::from("DIVISION SIGN")),
        _ => {}
    }
    let (capital, at) = if cp < 0xE0 { (true, cp - 0xC0) } else { (false, cp - 0xE0) };
    LATIN1.split(' ').nth(at as usize).map(|t| latin_token(t, capital))
}

fn latin_a(cp: u32) -> Option<String> {
    let mut at = 0x100;
    for token in LATIN_A.split(' ').filter(|t| !t.is_empty()) {
        let (single, capital, token) = match token.as_bytes()[0] {
            b'^' => (true, true, &token[1..]),
            b'_' => (true, false, &token[1..]),
            _ => (false, true, token),
        };
        if single {
            if cp == at {
                return Some(latin_token(token, capital));
            }
            at += 1;
        } else {
            if cp == at || cp == at + 1 {
                return Some(latin_token(token, cp == at));
            }
            at += 2;
        }
    }
    None
}

fn box_name(cp: u32) -> Option<String> {
    let code = BOX.split(' ').filter(|t| !t.is_empty()).nth((cp - 0x2500) as usize)?;
    let words: Vec<&str> = code.chars().filter_map(|c| BOX_WORDS.iter().find(|(k, _)| *k == c).map(|(_, v)| *v)).collect();
    Some(format!("BOX DRAWINGS {}", words.join(" ")))
}

fn algorithmic(cp: u32) -> Option<String> {
    Some(match cp {
        0x30..=0x39 => format!("DIGIT {}", DIGITS[(cp - 0x30) as usize]),
        0x41..=0x5A => format!("LATIN CAPITAL LETTER {}", char::from_u32(cp)?),
        0x61..=0x7A => format!("LATIN SMALL LETTER {}", char::from_u32(cp - 32)?),
        0xC0..=0xFF => return latin1(cp),
        0x100..=0x17F => return latin_a(cp),
        0x391..=0x3A9 if cp != 0x3A2 => format!("GREEK CAPITAL LETTER {}", GREEK[(cp - 0x391) as usize]),
        0x3B1..=0x3C9 => format!("GREEK SMALL LETTER {}", GREEK[(cp - 0x3B1) as usize]),
        0x400..=0x40F => format!("CYRILLIC CAPITAL LETTER {}", CYRILLIC_EXT[(cp - 0x400) as usize]),
        0x410..=0x42F => format!("CYRILLIC CAPITAL LETTER {}", CYRILLIC[(cp - 0x410) as usize]),
        0x430..=0x44F => format!("CYRILLIC SMALL LETTER {}", CYRILLIC[(cp - 0x430) as usize]),
        0x450..=0x45F => format!("CYRILLIC SMALL LETTER {}", CYRILLIC_EXT[(cp - 0x450) as usize]),
        0x2070 | 0x2074..=0x2079 => format!("SUPERSCRIPT {}", DIGITS[(cp - 0x2070) as usize]),
        0x2071 => String::from("SUPERSCRIPT LATIN SMALL LETTER I"),
        0x207A..=0x207E => format!("SUPERSCRIPT {}", SCRIPT_SIGNS[(cp - 0x207A) as usize]),
        0x207F => String::from("SUPERSCRIPT LATIN SMALL LETTER N"),
        0x2080..=0x2089 => format!("SUBSCRIPT {}", DIGITS[(cp - 0x2080) as usize]),
        0x208A..=0x208E => format!("SUBSCRIPT {}", SCRIPT_SIGNS[(cp - 0x208A) as usize]),
        0x2150..=0x215E => format!("VULGAR FRACTION {}", FRACTIONS[(cp - 0x2150) as usize]),
        0x215F => String::from("FRACTION NUMERATOR ONE"),
        0x2160..=0x216F => format!("ROMAN NUMERAL {}", ROMAN[(cp - 0x2160) as usize]),
        0x2170..=0x217F => format!("SMALL ROMAN NUMERAL {}", ROMAN[(cp - 0x2170) as usize]),
        0x2500..=0x257F => return box_name(cp),
        0x4E00..=0x9FFF => format!("CJK UNIFIED IDEOGRAPH-{cp:04X}"),
        _ => return None,
    })
}

pub fn name(cp: u32) -> Option<String> {
    algorithmic(cp).or_else(|| from_table(cp))
}

pub fn aliases(cp: u32) -> &'static str {
    ALIASES.iter().find(|(c, _)| *c == cp).map_or("", |(_, a)| *a)
}

pub fn block(cp: u32) -> &'static str {
    BLOCKS.iter().find(|(a, b, _)| cp >= *a && cp <= *b).map_or("Unicode", |(_, _, n)| *n)
}

const PROPER: &[&str] = &[
    "LATIN", "GREEK", "CYRILLIC", "ROMAN", "INDIAN", "TURKISH", "FRENCH", "GERMAN", "NORDIC", "DAVID", "MALTESE", "UKRAINIAN", "BYELORUSSIAN-UKRAINIAN",
    "CELSIUS", "FAHRENHEIT", "ANGSTROM", "OHM", "KELVIN", "PLANCK", "EULER", "TIRONIAN",
];

pub fn pretty(name: &str) -> String {
    let words: Vec<&str> = name.split(' ').collect();
    let latin = words.first() == Some(&"LATIN");
    let mut out = String::new();
    for (i, w) in words.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let prev = if i > 0 { words[i - 1] } else { "" };
        let after_letter = matches!(prev, "LETTER" | "LIGATURE" | "CAPITAL" | "SMALL");
        let word = if *w == "CJK" || (w.len() == 1 && (*w != "A" || after_letter)) || (latin && after_letter && w.len() <= 2) {
            w.to_string()
        } else if PROPER.contains(w) {
            capitalise(&w.to_lowercase())
        } else {
            w.split('-').map(|part| if part.chars().any(|c| c.is_ascii_digit()) && part.len() > 2 { part.to_string() } else { part.to_lowercase() }).collect::<Vec<_>>().join("-")
        };
        out.push_str(&if i == 0 { capitalise(&word) } else { word });
    }
    out
}

fn capitalise(w: &str) -> String {
    let mut c = w.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}
