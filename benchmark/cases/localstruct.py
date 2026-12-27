class Point:
    __slots__ = ("x", "y")

    def __init__(self, x, y):
        self.x = x
        self.y = y

    def sum(self):
        return self.x + self.y


def step(n):
    p = Point(n, 7)
    i = 0
    total = 0
    while i < 20:
        total = (total + p.sum() + p.y) % 1000003
        p.x = p.x + 1
        i = i + 1
    return total


i = 0
total = 0
while i < 60000:
    total = (total + step(i)) % 1000003
    i = i + 1
print("total =", total)
