package bar;

import bar.Shape;
import java.util.List;

public class Circle implements Shape {
    private static final double PI = 3.14159;
    private final double radius;
    private final List<Double> radii;

    public Circle(double radius) {
        this.radius = radius;
        this.radii = List.of(radius);
    }

    @Override
    public double area() {
        return PI * radius * radius;
    }

    @Override
    public String name() {
        return "circle:" + radius;
    }

    public List<Double> radii() {
        return radii;
    }

    public static Circle unit() {
        return new Circle(1.0);
    }
}
