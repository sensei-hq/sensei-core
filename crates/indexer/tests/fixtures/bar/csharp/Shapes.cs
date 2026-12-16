using System;
using System.Collections.Generic;

namespace Bar
{
    public interface IShape
    {
        double Area();
        string Name();
    }

    public abstract class Shape : IShape
    {
        public abstract double Area();
        public abstract string Name();
    }

    public class Circle : Shape
    {
        private static readonly double Pi = 3.14159;
        private readonly double _radius;
        private readonly List<double> _radii;

        public Circle(double radius)
        {
            _radius = radius;
            _radii = new List<double> { radius };
        }

        public override double Area() => Pi * _radius * _radius;

        public override string Name() => "circle";

        public IReadOnlyList<double> Radii() => _radii;

        public static Circle Unit() => new Circle(1.0);
    }

    public class Disc : Circle
    {
        private readonly string _label;

        public Disc(double radius, string label) : base(radius)
        {
            _label = label;
        }

        public override double Area() => base.Area() * 2.0;

        public override string Name() => _label;
    }

    public class Registry<T> where T : IShape
    {
        private readonly List<T> _shapes = new List<T>();

        public void Add(T shape) => _shapes.Add(shape);

        public double TotalArea()
        {
            double total = 0.0;
            foreach (IShape shape in _shapes)
            {
                total += shape.Area();
            }
            return total;
        }

        public static Registry<Circle> Circles()
        {
            var registry = new Registry<Circle>();
            registry.Add(Circle.Unit());
            return registry;
        }
    }
}
