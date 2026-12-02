"""Recursive Fibonacci — stresses function-call overhead."""


def fib(n):
    return n if n < 2 else fib(n - 1) + fib(n - 2)


if __name__ == "__main__":
    print(f"fib(30) = {fib(30)}")
