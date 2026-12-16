package bar;

import bar.Circle;

public class Disc extends Circle {
    private final String label;

    public Disc(double radius, String label) {
        super(radius);
        this.label = label;
    }

    @Override
    public double area() {
        return super.area() * 2.0;
    }

    @Override
    public String name() {
        return label;
    }
}
