.PHONY: build run seed test

IMAGE_NAME = timelock-service
CONTAINER_NAME = timelock-service
PORT = 6011
TODAY := $(shell date -u +%F)

build:
	docker build --pull --build-arg APT_UPGRADE_DATE=$(TODAY) -t $(IMAGE_NAME) .

test:
	cd backend && cargo test

seed:
	python3 scripts/seed_bonds.py

run:
	@echo "Restarting container..."
	docker stop $(CONTAINER_NAME) 2>/dev/null || true
	docker rm $(CONTAINER_NAME) 2>/dev/null || true
	docker run --restart always -d --name $(CONTAINER_NAME) \
		--network host \
		--env-file .env \
		-e PORT=$(PORT) \
		-v $(PWD)/backend/data:/app/data \
		$(IMAGE_NAME)
	@echo "Container $(CONTAINER_NAME) is running at http://localhost:$(PORT)"
