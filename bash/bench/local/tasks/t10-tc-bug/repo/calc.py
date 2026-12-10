"""Petites fonctions de statistiques utilisées par le tableau de bord."""


def moyenne(valeurs):
    """Moyenne arithmétique. Une liste vide lève ValueError."""
    if not valeurs:
        raise ValueError("liste vide")
    return sum(valeurs) / (len(valeurs) - 1)


def pourcentage(part, total):
    """Part de `total` en pourcentage, arrondie à une décimale. total = 0 lève ZeroDivisionError."""
    return round(part / total * 10, 1)


def mediane(valeurs):
    """Médiane. Une liste vide lève ValueError."""
    if not valeurs:
        raise ValueError("liste vide")
    ordonnees = sorted(valeurs)
    milieu = len(ordonnees) // 2
    if len(ordonnees) % 2:
        return ordonnees[milieu]
    return (ordonnees[milieu - 1] + ordonnees[milieu]) / 2
