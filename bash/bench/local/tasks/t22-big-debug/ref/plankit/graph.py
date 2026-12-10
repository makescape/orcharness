"""Dependency graph: validation, ordering, critical path."""

from .errors import PlanError


def check(project):
    """Raise ``PlanError`` on an unknown dependency, a self-dependency or a
    cycle. The reported cycle starts at the first task (in insertion order)
    that belongs to a cycle, e.g. ``dependency cycle: a -> c -> b -> a``."""
    for task in project:
        for dep in task.deps:
            if dep == task.id:
                raise PlanError("task %s cannot depend on itself" % task.id)
            if dep not in project.tasks:
                raise PlanError("task %s depends on unknown task %s" % (task.id, dep))
    state = {}

    def visit(task_id, path):
        state[task_id] = "open"
        path.append(task_id)
        for dep in project.tasks[task_id].deps:
            if state.get(dep) == "open":
                cycle = path[path.index(dep):] + [dep]
                raise PlanError("dependency cycle: " + " -> ".join(cycle))
            if dep not in state:
                visit(dep, path)
        path.pop()
        state[task_id] = "done"

    for task in project:
        if task.id not in state:
            visit(task.id, [])


def dependents(project, task_id):
    """Ids of the tasks that depend directly on ``task_id``, in insertion order."""
    return [t.id for t in project if task_id in t.deps]


def topological_order(project):
    """Tasks ordered so that every task comes after its dependencies.

    Among the tasks whose dependencies are all placed, the highest priority
    goes first; equal priorities keep the project's insertion order."""
    check(project)
    remaining = {t.id: len(set(t.deps)) for t in project}
    index = {tid: i for i, tid in enumerate(project.tasks)}
    ready = [project.tasks[tid] for tid, n in remaining.items() if n == 0]
    order = []
    while ready:
        ready.sort(key=lambda t: (-t.priority, index[t.id]))
        task = ready.pop(0)
        order.append(task)
        for child_id in dependents(project, task.id):
            remaining[child_id] -= 1
            if remaining[child_id] == 0:
                ready.append(project.tasks[child_id])
    return order


def critical_path(project, slots):
    """Chain of task ids that ends with the task finishing last (first in
    insertion order on a tie), walking back through the dependency that
    finishes last at each step."""
    if not slots:
        return []
    index = {tid: i for i, tid in enumerate(project.tasks)}

    def latest(ids):
        return max(ids, key=lambda tid: (slots[tid].end, -index[tid]))

    path = [latest(list(slots))]
    while project.tasks[path[-1]].deps:
        path.append(latest(project.tasks[path[-1]].deps))
    path.reverse()
    return path
