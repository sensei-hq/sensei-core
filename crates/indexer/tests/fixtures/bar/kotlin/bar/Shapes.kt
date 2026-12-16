package bar

interface Shape {
    fun area(): Double
    fun name(): String
}

abstract class BaseShape : Shape

class Circle(private val radius: Double) : BaseShape() {
    private val radii: List<Double> = listOf(radius)

    override fun area(): Double = PI * radius * radius

    override fun name(): String = "circle"

    fun radii(): List<Double> = radii

    companion object {
        const val PI: Double = 3.14159

        fun unit(): Circle = Circle(1.0)
    }
}

class Disc(radius: Double, private val label: String) : Circle(radius) {
    override fun area(): Double = super.area() * 2.0

    override fun name(): String = label
}

class Registry<T : Shape> {
    private val shapes: MutableList<T> = mutableListOf()

    fun add(shape: T) {
        shapes.add(shape)
    }

    fun totalArea(): Double {
        var total = 0.0
        for (shape in shapes) {
            total += shape.area()
        }
        return total
    }
}

object Shapes {
    fun circles(): Registry<Circle> {
        val registry = Registry<Circle>()
        registry.add(Circle.unit())
        return registry
    }
}
