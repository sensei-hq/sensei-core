from shapes import Circle, Disc, Shape


def total_area(shapes: list[Shape]) -> float:
    total: float = 0.0
    for shape in shapes:
        total += shape.area()
    return total


def main() -> None:
    unit = Circle.unit()
    disc = Disc(2.0, "disc")
    print(total_area([unit, disc]))
    print(Circle.describe(3.0))


if __name__ == "__main__":
    main()
