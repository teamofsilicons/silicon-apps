"""Ed25519 as RFC 8032 describes it, for made-up test keys only. Small and slow, but needs no package."""
import hashlib

P = 2 ** 255 - 19
ORDER = 2 ** 252 + 27742317777372353535851937790883648493
D = -121665 * pow(121666, -1, P) % P
ROOT = pow(2, (P - 1) // 4, P)


def _number(*parts):
    return int.from_bytes(hashlib.sha512(b''.join(parts)).digest(), 'little')


def _add(a, b):
    e, f = (a[1] - a[0]) * (b[1] - b[0]) % P, (a[1] + a[0]) * (b[1] + b[0]) % P
    g, h = 2 * a[3] * b[3] * D % P, 2 * a[2] * b[2] % P
    e, f, g, h = f - e, h - g, h + g, f + e
    return e * f % P, g * h % P, f * g % P, e * h % P


def _times(number, point):
    result = (0, 1, 1, 0)
    while number:
        if number & 1:
            result = _add(result, point)
        point, number = _add(point, point), number >> 1
    return result


def _x(y, odd):
    square = (y * y - 1) * pow(D * y * y + 1, -1, P) % P
    if not square:
        return None if odd else 0
    x = pow(square, (P + 3) // 8, P)
    if (x * x - square) % P:
        x = x * ROOT % P
    if (x * x - square) % P:
        return None
    return P - x if x & 1 != odd else x


def _pack(point):
    inverse = pow(point[2], -1, P)
    return (point[1] * inverse % P | (point[0] * inverse % P & 1) << 255).to_bytes(32, 'little')


def _unpack(data):
    y = int.from_bytes(data, 'little')
    odd, y = y >> 255, y & (1 << 255) - 1
    x = _x(y, odd) if y < P else None
    return None if x is None else (x, y, 1, x * y % P)


_Y = 4 * pow(5, -1, P) % P
BASE = (_x(_Y, 0), _Y, 1, _x(_Y, 0) * _Y % P)


def _secret(seed):
    digest = hashlib.sha512(seed).digest()
    return int.from_bytes(digest[:32], 'little') & (1 << 254) - 8 | 1 << 254, digest[32:]


def public(seed):
    return _pack(_times(_secret(seed)[0], BASE))


def sign(seed, message):
    number, prefix = _secret(seed)
    once = _number(prefix, message) % ORDER
    point = _pack(_times(once, BASE))
    return point + ((once + _number(point, public(seed), message) * number) % ORDER).to_bytes(32, 'little')


def verify(key, message, signature):
    if len(key) != 32 or len(signature) != 64:
        return False
    owner, point, number = _unpack(key), _unpack(signature[:32]), int.from_bytes(signature[32:], 'little')
    if owner is None or point is None or number >= ORDER:
        return False
    left = _times(number, BASE)
    right = _add(point, _times(_number(signature[:32], key, message) % ORDER, owner))
    return _pack(left) == _pack(right)
