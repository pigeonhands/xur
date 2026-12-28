class Point:
    __slots__ = ("x", "y")

    def __init__(self, x, y):
        self.x = x
        self.y = y


points = [Point(0, 1), Point(2, 3), Point(4, 5)]
i = 0
while i < 1000000:
    points[i % 3].x = points[i % 3].y + i
    i = i + 1
print(points[0].x, points[1].x, points[2].x)
