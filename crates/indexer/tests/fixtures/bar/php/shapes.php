<?php

namespace Bar;

interface Shape
{
    public function area(): float;
    public function name(): string;
}

class Circle implements Shape
{
    private static float $pi = 3.14159;
    private float $radius;
    /** @var float[] */
    private array $radii;

    public function __construct(float $radius)
    {
        $this->radius = $radius;
        $this->radii = [$radius];
    }

    public function area(): float
    {
        return self::$pi * $this->radius * $this->radius;
    }

    public function name(): string
    {
        return 'circle';
    }

    /** @return float[] */
    public function radii(): array
    {
        return $this->radii;
    }

    public static function unit(): Circle
    {
        return new Circle(1.0);
    }
}

class Disc extends Circle
{
    private string $label;

    public function __construct(float $radius, string $label)
    {
        parent::__construct($radius);
        $this->label = $label;
    }

    public function area(): float
    {
        return parent::area() * 2.0;
    }

    public function name(): string
    {
        return $this->label;
    }
}

class Registry
{
    /** @var Shape[] */
    private array $shapes = [];

    public function add(Shape $shape): void
    {
        $this->shapes[] = $shape;
    }

    public function totalArea(): float
    {
        $total = 0.0;
        foreach ($this->shapes as $shape) {
            $total += $shape->area();
        }
        return $total;
    }
}
