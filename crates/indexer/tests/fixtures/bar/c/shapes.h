#ifndef BAR_SHAPES_H
#define BAR_SHAPES_H

struct shape {
    double radius;
    const char *label;
};

struct circle {
    struct shape base;
    double pi;
};

struct circle circle_new(double radius, const char *label);
double circle_area(const struct circle *circle);
const char *circle_name(const struct circle *circle);
struct circle circle_unit(void);

struct registry {
    struct circle *items;
    int count;
};

void registry_add(struct registry *registry, struct circle circle);
double registry_total_area(const struct registry *registry);

#endif
