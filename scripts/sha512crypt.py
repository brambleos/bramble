import hashlib
import secrets

ALPHABET = "./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"
ORDER = [
    (0, 21, 42), (22, 43, 1), (44, 2, 23), (3, 24, 45), (25, 46, 4), (47, 5, 26), (6, 27, 48),
    (28, 49, 7), (50, 8, 29), (9, 30, 51), (31, 52, 10), (53, 11, 32), (12, 33, 54), (34, 55, 13),
    (56, 14, 35), (15, 36, 57), (37, 58, 16), (59, 17, 38), (18, 39, 60), (40, 61, 19), (62, 20, 41),
]
DEFAULT_ROUNDS = 5000


def _repeat(block, length):
    return (block * (length // len(block) + 1))[:length]


def _encode(digest):
    out = []
    for a, b, c in ORDER:
        w = digest[a] << 16 | digest[b] << 8 | digest[c]
        for _ in range(4):
            out.append(ALPHABET[w & 63])
            w >>= 6
    w = digest[63]
    for _ in range(2):
        out.append(ALPHABET[w & 63])
        w >>= 6
    return "".join(out)


def crypt(password, setting):
    p = password.encode()
    if not setting.startswith("$6$"):
        raise ValueError("not a $6$ setting")
    rest = setting[3:]
    rounds, custom = DEFAULT_ROUNDS, False
    if rest.startswith("rounds="):
        value, _, rest = rest[7:].partition("$")
        rounds, custom = min(max(int(value), 1000), 999_999_999), True
    s = rest.split("$", 1)[0][:16].encode()

    b = hashlib.sha512(p + s + p).digest()
    a = hashlib.sha512(p + s + _repeat(b, len(p)))
    n = len(p)
    while n:
        a.update(b if n & 1 else p)
        n >>= 1
    c = a.digest()
    p2 = _repeat(hashlib.sha512(p * len(p)).digest(), len(p))
    s2 = _repeat(hashlib.sha512(s * (16 + c[0])).digest(), len(s))
    for i in range(rounds):
        h = hashlib.sha512(p2 if i & 1 else c)
        if i % 3:
            h.update(s2)
        if i % 7:
            h.update(p2)
        h.update(c if i & 1 else p2)
        c = h.digest()
    head = f"$6$rounds={rounds}$" if custom else "$6$"
    return f"{head}{s.decode()}${_encode(c)}"


def new_hash(password, rounds=20000):
    salt = "".join(secrets.choice(ALPHABET) for _ in range(16))
    return crypt(password, f"$6$rounds={rounds}${salt}")
