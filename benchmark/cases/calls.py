"""Call benchmark — stresses the fixed cost of a call."""


class Point:
    def __init__(self, x, y):
        self.x = x
        self.y = y


def add(a, b):
    return a + b


def twice(a):
    return a * 2


def norm(p):
    return p.x + p.y


if __name__ == "__main__":
    p = Point(3, 4)
    i = 0
    total = 0
    while i < 2000000:
        total = (total + add(i, 1) + twice(i) + norm(p)) % 1000000007
        i = i + 1
    print(f"sum = {total}")
