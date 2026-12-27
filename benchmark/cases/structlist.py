class Point:
    __slots__ = ("x", "y")

    def __init__(self, x, y):
        self.x = x
        self.y = y

    def sum(self):
        return self.x + self.y


def step(n):
    points = [Point(n, 1), Point(2, 3)]
    total = 0
    for p in points:
        total = total + p.sum()
    i = 0
    while i < 20:
        total = (total + points[i % 2].sum()) % 1000003
        i = i + 1
    return total


i = 0
total = 0
while i < 60000:
    total = (total + step(i)) % 1000003
    i = i + 1
print("total =", total)
