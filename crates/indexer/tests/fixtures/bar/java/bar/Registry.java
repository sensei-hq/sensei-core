package bar;

import bar.Shape;
import java.util.ArrayList;
import java.util.List;

public class Registry<T extends Shape> {
    private final List<T> shapes = new ArrayList<>();

    public void add(T shape) {
        shapes.add(shape);
    }

    public double totalArea() {
        double total = 0.0;
        for (Shape shape : shapes) {
            total += shape.area();
        }
        return total;
    }

    public static Registry<Circle> circles() {
        Registry<Circle> registry = new Registry<>();
        registry.add(Circle.unit());
        return registry;
    }
}
