class Limiter:
    def __init__(self, limit, window, clock):
        raise NotImplementedError

    def allow(self, key):
        raise NotImplementedError

    def remaining(self, key):
        raise NotImplementedError

    def retry_after(self, key):
        raise NotImplementedError
