#include "shapes.h"

#include <stdlib.h>

static const double PI_VALUE = 3.14159;

static double scaled_area(double radius)
{
    return PI_VALUE * radius * radius;
}

struct circle circle_new(double radius, const char *label)
{
    struct circle circle;
    circle.base.radius = radius;
    circle.base.label = label;
    circle.pi = PI_VALUE;
    return circle;
}

double circle_area(const struct circle *circle)
{
    return scaled_area(circle->base.radius);
}

const char *circle_name(const struct circle *circle)
{
    return circle->base.label;
}

struct circle circle_unit(void)
{
    return circle_new(1.0, "unit");
}

void registry_add(struct registry *registry, struct circle circle)
{
    registry->items = realloc(registry->items, sizeof(struct circle) * (registry->count + 1));
    registry->items[registry->count] = circle;
    registry->count += 1;
}

double registry_total_area(const struct registry *registry)
{
    double total = 0.0;
    for (int i = 0; i < registry->count; i++) {
        total += circle_area(&registry->items[i]);
    }
    return total;
}
