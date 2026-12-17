"""Method-call benchmark — stresses runtime method dispatch."""


class Counter:
    def __init__(self, step):
        self.step = step

    def get(self):
        return self.step

    def scaled(self, k):
        return self.step * k


if __name__ == "__main__":
    c = Counter(3)
    xs = [1, 2, 3, 4]
    i = 0
    total = 0
    while i < 2000000:
        total = (total + c.get() + c.scaled(i % 7) + len(xs)) % 1000000007
        i = i + 1
    print(f"sum = {total}")
