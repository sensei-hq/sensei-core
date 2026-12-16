from abc import ABC, abstractmethod
from typing import List


class Shape(ABC):
    @abstractmethod
    def area(self) -> float:
        ...

    @abstractmethod
    def name(self) -> str:
        ...


class Circle(Shape):
    PI: float = 3.14159

    def __init__(self, radius: float) -> None:
        self.radius: float = radius
        self.radii: List[float] = [radius]

    def area(self) -> float:
        return Circle.PI * self.radius * self.radius

    def name(self) -> str:
        return "circle"

    @classmethod
    def unit(cls) -> "Circle":
        return cls(1.0)

    @staticmethod
    def describe(radius: float) -> str:
        circle = Circle(radius)
        return circle.name()


class Disc(Circle):
    def __init__(self, radius: float, label: str) -> None:
        super().__init__(radius)
        self.label: str = label

    def name(self) -> str:
        return self.label
