"""Struct field-access benchmark — stresses attribute get/set on an instance,
not arithmetic. Each iteration reads three fields and writes one.

Kept modular so the running sum stays within i64 (matching xur): this compares
field-access speed, not Python's arbitrary-precision int semantics.
"""


class Point:
    def __init__(self, x, y, z):
        self.x = x
        self.y = y
        self.z = z


def main():
    p = Point(0, 7, 13)
    i = 0
    total = 0
    while i < 5000000:
        total = (total + p.x + p.y + p.z) % 1000000007
        p.x = p.x + 1
        i += 1
    print(f"sum = {total}")


if __name__ == "__main__":
    main()
