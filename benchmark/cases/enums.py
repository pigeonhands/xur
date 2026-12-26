"""Matching: build two values with fields each round, and match on three."""


class Square:
    __slots__ = __match_args__ = ("a",)

    def __init__(self, a):
        self.a = a


class Rect:
    __slots__ = __match_args__ = ("a", "b")

    def __init__(self, a, b):
        self.a = a
        self.b = b


class Empty:
    pass


EMPTY = Empty()


def area(shape):
    match shape:
        case Square(a):
            return a * a
        case Rect(a, b):
            return a * b
        case Empty():
            return 0


def main():
    i = 0
    total = 0
    while i < 1000000:
        total = total + area(Square(i % 10)) + area(Rect(i % 7, 3)) + area(EMPTY)
        total = total % 1000000007
        i = i + 1
    print(f"sum = {total}")


if __name__ == "__main__":
    main()
